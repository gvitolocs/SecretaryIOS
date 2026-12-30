import SwiftUI

// The Plugins tab (owner, 2026-12-11): one home-screen grid of every app Lucina has. A built-in, a plugin the
// owner installed and the store itself are the same tile — an icon and a name. What is live this moment is a
// badge, an accent fill or a grey dot, never a sentence.

struct Plugin: Identifiable {
    let id: String
    let icon: String
    /// A built-in's name is in the string table.
    var title: LocalizedStringKey? = nil
    /// A plugin the server installed brings its own name, and it is not translated.
    var name: String? = nil
    /// A count that is true this moment (parcels on the way, agents waiting): a badge on the icon.
    var badge: Int? = nil
    /// Shown in the accent colour while something is running (a recording, a backup).
    var isActive = false
    /// The small grey dot of an installed plugin whose own service does not answer.
    var isOffline = false
    let open: @MainActor () -> Void

    /// A count nothing has answered with, or a count of zero, is no badge.
    static func count(_ value: Int?) -> Int? {
        guard let value, value > 0 else { return nil }
        return value
    }

    /// The tile's icon: the manifest's own symbol when it names one this app can draw, a puzzle piece otherwise.
    /// The trading desk is drawn by this app, so it is a chart whatever its manifest asked for.
    static func glyph(for plugin: DynamicPlugin) -> String {
        if isTrading(plugin.id) || plugin.icon == "chart" { return "chart.line.uptrend.xyaxis" }
        guard let icon = plugin.icon, Plugin.isSymbol(icon) else { return "puzzlepiece.extension" }
        return icon
    }

    /// The plugin this app draws as its own screen instead of a web page in a pane.
    static func isTrading(_ id: String) -> Bool { id == "lucina-trading" || id == "trading" }

    /// An SF Symbol is a bare word of letters, digits, dots and dashes; an asset address is not.
    static func isSymbol(_ icon: String) -> Bool {
        guard !icon.isEmpty else { return false }
        if icon.contains("/") || icon.contains("\\") || icon.contains(":") || icon.contains(" ") { return false }
        guard let dot = icon.lastIndex(of: ".") else { return true }
        return !Self.fileExtensions.contains(String(icon[icon.index(after: dot)...]).lowercased())
    }

    static let fileExtensions: Set<String> = ["png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "avif", "pdf", "json"]

    @MainActor static func all(_ app: AppModel, showAdult: Bool = AdultPlugins.isShown) -> [Plugin] {
        [
            Plugin(id: "gallery", icon: "photo.on.rectangle.angled", title: "Gallery",
                   badge: Self.count(app.backup.backedUp),
                   isActive: app.backup.remaining > 0) { app.showGallery = true },
            Plugin(id: "calendar", icon: "calendar", title: "Calendar") { app.showCalendar = true },
            Plugin(id: "mail", icon: "envelope", title: "Mail") { app.showMail = true },
            Plugin(id: "drive", icon: "externaldrive", title: "Drive") { app.openDrive() },
            Plugin(id: "memos", icon: app.memos.recorder.isActive ? "waveform.circle.fill" : "waveform",
                   title: "Voice memos",
                   isActive: app.memos.recorder.isActive) { app.showMemos = true },
            Plugin(id: "films", icon: "film", title: "Theater") { app.showMedia = true },
            Plugin(id: "instagram", icon: "camera", title: "Instagram") { app.showInstagram = true },
            Plugin(id: "pixiv", icon: "paintpalette", title: "Pixiv") { app.showPixiv = true },
        ] + (showAdult ? [
            Plugin(id: "nclient", icon: "book", title: "NClient") { app.showNClient = true },
        ] : []) + [
            Plugin(id: "pokemon", icon: "gamecontroller", title: "Pokémon") { app.showPokemon = true },
            Plugin(id: "allChats", icon: "bubble.left.and.bubble.right", title: "All chats") { app.showAllChats = true },
            Plugin(id: "computer", icon: "desktopcomputer", title: "Lucina's computer") { app.showComputer = true },
            Plugin(id: "phone", icon: "iphone", title: "Lucina's phone") { app.showPhone = true },
            Plugin(id: "callers", icon: "person.fill.questionmark", title: "Who called?",
                   isActive: app.callers.extensionStatus == .disabled) { app.showCallers = true },
            Plugin(id: "parcels", icon: "shippingbox", title: "Parcels",
                   badge: Self.count(app.parcels.hasLoaded ? ParcelText.onTheWay(app.parcels.parcels) : nil)) { app.showParcels = true },
            Plugin(id: "qrSignIn", icon: "qrcode.viewfinder", title: "Scan QR code") { app.showQrSignIn = true },
            Plugin(id: "notes", icon: "doc.text", title: "Notes") { app.showNotes = true },
            Plugin(id: "vault", icon: "books.vertical", title: "Vault") { app.showVault = true },
            Plugin(id: "secrets", icon: "key.fill", title: "LucinaSecrets") { app.showSecrets = true },
            Plugin(id: "tasks", icon: "checkmark.circle", title: "Tasks") { app.showTasks = true },
            Plugin(id: "agents", icon: "terminal", title: "Agents",
                   badge: Self.agentsBadge(app)) { app.showAgents = true },
            Plugin(id: "server", icon: "server.rack", title: "Server",
                   badge: Self.count(app.server.overview?.needCount),
                   isActive: app.server.overview?.overall == .crit) { app.showServer = true },
            Plugin(id: "pokoin", icon: "chart.bar.doc.horizontal", title: "Pokoin",
                   badge: Self.count(app.pokoin.overview?.needCount),
                   isActive: app.pokoin.overview?.overall == .crit) { app.showPokoin = true },
            Plugin(id: "countdown", icon: "hourglass", title: "Countdown") { app.showCountdowns = true },
            Plugin(id: "wardrobe", icon: "tshirt", title: "Wardrobe") { app.wardrobe.presented = true },
        ]
    }

    /// How many agents are waiting for the owner.
    @MainActor private static func agentsBadge(_ app: AppModel) -> Int? {
        Self.count(app.agents.items.filter { $0.bucket == .needsInput }.count)
    }

    /// The last tile of the grid: the store is one more app.
    static let storeId = "store"
    static let storeIcon = "storefront"
}

struct PluginsView: View {
    @Environment(AppModel.self) private var app
    @AppStorage(AdultPlugins.key) private var showAdult = true
    /// The installed plugin whose pane is pushed.
    @State private var openPlugin: DynamicPlugin?
    /// The installed plugin a long-press asked to remove: the confirmation names it.
    @State private var removing: DynamicPlugin?
    /// The store, pushed like any other app.
    @State private var showStore = false

    private var plugins: DynamicPluginsStore { app.dynamicPlugins }

    var body: some View {
        @Bindable var app = app
        ScrollView {
            if let failure = plugins.actionError {
                ErrorBanner(message: failure) { plugins.actionError = nil }
                    .padding(.top, LucinaTokens.Space.md)
            }
            if let failure = plugins.loadError {
                ErrorBanner(message: failure) { plugins.loadError = nil }
                    .padding(.top, LucinaTokens.Space.md)
            }
            StatGrid {
                ForEach(Plugin.all(app, showAdult: showAdult)) { plugin in
                    PluginCard(plugin: plugin)
                }
                ForEach(plugins.installed) { plugin in
                    PluginCard(plugin: installedTile(plugin))
                        .contextMenu {
                            Button("Remove", systemImage: "trash", role: .destructive) { removing = plugin }
                        }
                }
                PluginCard(plugin: Plugin(id: Plugin.storeId, icon: Plugin.storeIcon, title: "Store") { showStore = true })
            }
            .padding(.top, LucinaTokens.Space.sm)
            .padding(.horizontal, LucinaTokens.Space.gutter)
            .padding(.bottom, LucinaTokens.Space.xxl)
        }
        .lucinaScreen("Plugins")
        .refreshable { await plugins.load() }
        .task { if !AppModel.isUnitTestHost { await plugins.load() } }
        .navigationDestination(item: $openPlugin) { plugin in
            if Plugin.isTrading(plugin.id) {
                TradingScreen(plugin: plugin)
            } else {
                PluginPaneView(plugin: plugin)
            }
        }
        .navigationDestination(isPresented: $showStore) { PluginStoreView(openPlugin: $openPlugin) }
        .modifier(ConfirmPluginRemoval(removing: $removing) { removeNow($0) })
        // The Server tile's badge ("2 need attention"): one look when the tab first shows.
        .task { if app.server.overview == nil, !AppModel.isUnitTestHost { await app.server.load() } }
        .task { if app.pokoin.overview == nil, !AppModel.isUnitTestHost { await app.pokoin.load() } }
        .navigationDestination(isPresented: $app.showGallery) { GalleryScreen() }
        .navigationDestination(isPresented: $app.showDrive) { DriveScreen().environment(app.drive).environment(app.driveNav) }
        .navigationDestination(isPresented: $app.showMemos) { MemosView().environment(app.memos) }
        .navigationDestination(isPresented: $app.showMedia) { FilmsView() }
        .navigationDestination(isPresented: $app.showNotes) { NotesView() }
        .navigationDestination(isPresented: $app.showVault) { VaultView() }
        .navigationDestination(isPresented: $app.showSecrets) { SecretsView() }
        .navigationDestination(isPresented: $app.showTasks) { TasksView() }
        .navigationDestination(isPresented: $app.showAgents) { AgentsView() }
        .navigationDestination(isPresented: $app.showServer) { ServerView() }
        .navigationDestination(isPresented: $app.showPokoin) { PokoinView() }
        .navigationDestination(isPresented: $app.showCountdowns) { CountdownsView() }
        .navigationDestination(isPresented: $app.showPokemon) { PokemonView() }
        .navigationDestination(isPresented: $app.showAllChats) { AllChatsView() }
        .navigationDestination(isPresented: $app.showComputer) { LucinaComputerView() }
        .navigationDestination(isPresented: $app.showPhone) { LucinaComputerView(initialSandbox: "android") }
        .navigationDestination(isPresented: $app.showCallers) { CallersView() }
        .navigationDestination(isPresented: $app.showParcels) { ParcelsView() }
        .navigationDestination(isPresented: $app.showCalendar) { CalendarScreen() }
        .navigationDestination(isPresented: $app.showMail) { MailView() }
        .navigationDestination(isPresented: $app.showInstagram) { InstagramScreen() }
        .navigationDestination(isPresented: $app.showPixiv) { PixivScreen() }
        .navigationDestination(isPresented: $app.showNClient) { NClientScreen() }
        .sheet(isPresented: $app.showQrSignIn) { QrSignInSheet() }
    }

    /// A plugin the owner installed is a tile like every other one.
    private func installedTile(_ plugin: DynamicPlugin) -> Plugin {
        Plugin(id: plugin.id, icon: Plugin.glyph(for: plugin), name: plugin.name,
               isOffline: plugins.onlineState(of: plugin) == .offline) { openPlugin = plugin }
    }

    /// The confirmation's answer: the removal is the server's, and its failure is the server's sentence.
    private func removeNow(_ plugin: DynamicPlugin) {
        Task { @MainActor in await plugins.remove(id: plugin.id) }
    }
}

/// One app in the grid: an icon and its name, and the live signal on the icon.
struct PluginCard: View {
    let plugin: Plugin

    var body: some View {
        Button(action: plugin.open) {
            Card(spacing: 10) {
                Image(systemName: plugin.icon)
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(plugin.isActive ? Theme.onAccent : Theme.accent)
                    .accessibilityHidden(true)
                    .frame(width: 44, height: 44)
                    .background(plugin.isActive ? Theme.accentFill : Theme.accentSoft, in: Circle())
                    .overlay(alignment: .topTrailing) { badge }
                    .overlay(alignment: .bottomTrailing) { offlineDot }
                name
            }
            .contentShape(RoundedRectangle(cornerRadius: Theme.cornerRadius, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("plugin-\(plugin.id)")
    }

    @ViewBuilder private var name: some View {
        if let title = plugin.title {
            Text(title)
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.text)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
        } else {
            Text(verbatim: plugin.name ?? "")
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.text)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
        }
    }

    @ViewBuilder private var badge: some View {
        if let count = plugin.badge {
            Text(verbatim: "\(count)")
                .font(.caption2.weight(.bold))
                .foregroundStyle(Theme.onAccent)
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(Theme.negative, in: Capsule())
                .offset(x: 5, y: -3)
        }
    }

    @ViewBuilder private var offlineDot: some View {
        if plugin.isOffline {
            Circle()
                .fill(Theme.textTertiary)
                .frame(width: 10, height: 10)
                .overlay(Circle().stroke(Theme.card, lineWidth: 2))
                .offset(x: 2, y: 2)
                .accessibilityLabel("Offline")
        }
    }
}
