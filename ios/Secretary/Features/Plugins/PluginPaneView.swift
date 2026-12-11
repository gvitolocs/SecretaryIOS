import os
import SwiftUI
import UIKit
import WebKit

// A dynamic plugin's pane: its own page, in the sandbox the gateway built for it. The answer at
// `/v1/plugins/<id>/ui/` carries `SANDBOX_CSP` (opaque origin, `connect-src 'none'`) and `BRIDGE_JS`, so the
// page has no network of its own — every `api/…` call arrives at PluginBridge and is made with this device's
// token. Nothing outside the plugin's own `ui/` prefix is ever shown here: a link leaves for Safari.

/// One installed plugin's page, pushed from the Plugins tab.
struct PluginPaneView: View {
    @Environment(AppModel.self) private var app
    let plugin: DynamicPlugin
    /// The page could not be loaded, in the app's own words.
    @State private var notice: String?

    var body: some View {
        content
            .safeAreaInset(edge: .top, spacing: 0) {
                if let notice {
                    ErrorBanner(message: notice) { self.notice = nil }
                        .padding(.horizontal, LucinaTokens.Space.gutter)
                        .padding(.vertical, 6)
                }
            }
            .navigationTitle(plugin.name)
            .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder private var content: some View {
        if let url = app.dynamicPlugins.paneURL(for: plugin) {
            PluginPaneWebView(url: url, token: app.dynamicPlugins.accessKey, pluginId: plugin.id,
                              store: app.dynamicPlugins, onNotice: { notice = $0 })
        } else {
            EmptyCard(icon: "puzzlepiece.extension",
                      title: "This plugin cannot open",
                      detail: "Sign in again, or install the plugin once more: the app has no address for it.")
                .padding(LucinaTokens.Space.gutter)
        }
    }
}

/// The web view itself: a pane of its own, on a data store that dies with it.
struct PluginPaneWebView: UIViewRepresentable {
    static let log = Logger(subsystem: "tech.getsecretary.app", category: "PluginPane")

    let url: URL
    let token: String?
    let pluginId: String
    let store: DynamicPluginsStore
    var onNotice: @MainActor (String?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(paneURL: url, pluginId: pluginId, store: store) }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        let preferences = WKWebpagePreferences()
        preferences.allowsContentJavaScript = true
        configuration.defaultWebpagePreferences = preferences
        // Nothing a plugin page writes outlives the pane: no cookies, no cache, no storage.
        configuration.websiteDataStore = .nonPersistent()
        configuration.allowsInlineMediaPlayback = true
        // The page's fetches come to this handler by the name `BRIDGE_JS` posts to, in the page's own world.
        configuration.userContentController.add(PluginBridgeMessageHandler(context.coordinator),
                                                name: PluginBridge.handlerName)
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = context.coordinator
        view.allowsLinkPreview = false
        view.allowsBackForwardNavigationGestures = false
        view.isOpaque = true
        view.backgroundColor = UIColor(Theme.page)
        context.coordinator.webView = view
        context.coordinator.loadedKey = loadKey
        if let request = Self.request(url: url, token: token) { view.load(request) }
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {
        context.coordinator.onNotice = onNotice
        guard context.coordinator.loadedKey != loadKey else { return }
        context.coordinator.loadedKey = loadKey
        if let request = Self.request(url: url, token: token) { view.load(request) }
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.configuration.userContentController.removeScriptMessageHandler(forName: PluginBridge.handlerName)
        view.navigationDelegate = nil
        view.stopLoading()
    }

    /// A token that arrives after the pane was built still has to go along, so it is part of what must reload.
    private var loadKey: String { url.absoluteString + "|" + (token ?? "") }

    /// The pane's first request, with the device token the way every authenticated call sends it. A non-HTTP
    /// address is refused here, so the pane can never be pointed at a file.
    static func request(url: URL, token: String?) -> URLRequest? {
        guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http" else { return nil }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        request.setValue("text/html,*/*", forHTTPHeaderField: "Accept")
        if let token, !token.isEmpty { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        return request
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate {
        /// The pane's own address: the prefix, the host and the scheme nothing here may leave.
        let paneURL: URL
        let pluginId: String
        let store: DynamicPluginsStore
        weak var webView: WKWebView?
        var loadedKey: String?
        var onNotice: (@MainActor (String?) -> Void)?

        init(paneURL: URL, pluginId: String, store: DynamicPluginsStore) {
            self.paneURL = paneURL
            self.pluginId = pluginId
            self.store = store
        }

        /// A `BRIDGE_JS` message: validated, made with this device's token, answered with the page's id.
        func received(_ message: Any?, isMainFrame: Bool, framePath: String?) {
            switch PluginBridge.validate(message, isMainFrame: isMainFrame, framePath: framePath, pluginId: pluginId) {
            case let .refused(id, reason):
                PluginPaneWebView.log.error("plugin bridge refused: \(reason.rawValue, privacy: .public)")
                answer(PluginBridge.refusalScript(id, reason: reason))
            case let .call(call):
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    let reply = await self.store.relay(call, pluginId: self.pluginId)
                    self.answer(PluginBridge.replyScript(call.id, reply: reply))
                }
            }
        }

        /// The answer goes to the page's world, where `BRIDGE_JS` keeps the fetch it is waiting on.
        private func answer(_ script: String?) {
            guard let script else { return }
            webView?.evaluateJavaScript(script, completionHandler: nil)
        }

        /// Only the pane's own prefix is shown here; anything else leaves for Safari, never into the pane.
        func webView(
            _ webView: WKWebView,
            decidePolicyFor action: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let target = action.request.url else {
                decisionHandler(.allow)
                return
            }
            if isOurs(target) {
                decisionHandler(.allow)
                return
            }
            decisionHandler(.cancel)
            // A tap or a form, to an address outside: Safari. A redirect or a subresource stays cancelled —
            // a plugin cannot push the owner somewhere else, and nothing of theirs loads here.
            let asked = action.navigationType == .linkActivated || action.navigationType == .formSubmitted
            let scheme = target.scheme?.lowercased()
            if asked, scheme == "http" || scheme == "https" || scheme == "mailto" {
                UIApplication.shared.open(target)
            }
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) { onNotice?(nil) }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error) {
            onNotice?(APIError.wrap(error).userMessage)
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: any Error) {
            onNotice?(APIError.wrap(error).userMessage)
        }

        /// Whether an address is this plugin's own page: the gateway it came from, and its `ui/` prefix written
        /// plainly. Anything else leaves for Safari or is cancelled.
        func isOurs(_ url: URL) -> Bool {
            guard let scheme = url.scheme?.lowercased(), scheme == paneURL.scheme?.lowercased() else { return false }
            guard scheme == "https" || scheme == "http" else { return false }
            guard url.host?.lowercased() == paneURL.host?.lowercased(), url.port == paneURL.port else { return false }
            guard let written = URLComponents(url: url, resolvingAgainstBaseURL: false)?.percentEncodedPath else {
                return false
            }
            return PluginBridge.paneStaysHere(written, pluginId: pluginId)
        }
    }
}

/// The user content controller holds its handler for the life of the web view, so this keeps the coordinator
/// weakly (the shape `ComputerWebView` uses too).
final class PluginBridgeMessageHandler: NSObject, WKScriptMessageHandler {
    weak var coordinator: PluginPaneWebView.Coordinator?

    init(_ coordinator: PluginPaneWebView.Coordinator) { self.coordinator = coordinator }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        let body = message.body
        let isMainFrame = message.frameInfo.isMainFrame
        // The frame's address as it was written: `URL.path` decodes an escape, and an escape is refused outright.
        let written = message.frameInfo.request.url.flatMap { URLComponents(url: $0, resolvingAgainstBaseURL: false) }
        let framePath = written?.percentEncodedPath
        Task { @MainActor [weak coordinator] in
            coordinator?.received(body, isMainFrame: isMainFrame, framePath: framePath)
        }
    }
}
