import SwiftUI

// The Plugins tab (owner, 2026-10-24): everything that is not Chat, Lucina, Shopping or
// Training + Weight is a plugin card here, instead of another tab. A new feature adds one entry to
// `Plugin.all` and, when it pushes a screen, a navigationDestination below.

struct Plugin: Identifiable {
    let id: String
    let icon: String
    let title: LocalizedStringKey
    var detail: String?
    /// Shown in the accent colour while something is running (a recording, a backup).
    var isActive = false
    let open: @MainActor () -> Void

    @MainActor static func all(_ app: AppModel, showAdult: Bool = AdultPlugins.isShown) -> [Plugin] {
        [
            Plugin(id: "gallery", icon: "photo.on.rectangle.angled", title: "Gallery",
                   detail: app.backup.backedUp > 0 ? String(localized: "\(app.backup.backedUp) backed up") : nil,
                   isActive: app.backup.remaining > 0) { app.showGallery = true },
            Plugin(id: "calendar", icon: "calendar", title: "Calendar",
                   detail: String(localized: "Lucina's calendar")) { app.showCalendar = true },
            Plugin(id: "mail", icon: "envelope", title: "Mail",
                   detail: String(localized: "LuciMail, with your Secretary sign-in")) { app.showMail = true },
            Plugin(id: "drive", icon: "externaldrive", title: "Drive",
                   detail: String(localized: "Archive, files and audio")) { app.openDrive() },
            Plugin(id: "memos", icon: app.memos.recorder.isActive ? "waveform.circle.fill" : "waveform",
                   title: "Voice memos",
                   detail: app.memos.recorder.isActive ? String(localized: "Recording") : nil,
                   isActive: app.memos.recorder.isActive) { app.showMemos = true },
            Plugin(id: "films", icon: "film", title: "Films",
                   detail: app.media.current.map(\.title) ?? String(localized: "Film and Dansk film")) { app.showMedia = true },
            Plugin(id: "instagram", icon: "camera", title: "Instagram",
                   detail: String(localized: "Profiles, stories and highlights")) { app.showInstagram = true },
            Plugin(id: "pixiv", icon: "paintpalette", title: "Pixiv",
                   detail: String(localized: "Rankings, search and bookmarks")) { app.showPixiv = true },
        ] + (showAdult ? [
            Plugin(id: "nclient", icon: "book", title: "NClient",
                   detail: String(localized: "Browse and read")) { app.showNClient = true },
        ] : []) + [
            Plugin(id: "pokemon", icon: "gamecontroller", title: "Pokémon",
                   detail: String(localized: "Lucina's game")) { app.showPokemon = true },
            Plugin(id: "allChats", icon: "bubble.left.and.bubble.right", title: "All chats",
                   detail: String(localized: "Conversations across devices and channels")) { app.showAllChats = true },
            Plugin(id: "computer", icon: "desktopcomputer", title: "Lucina's computer",
                   detail: String(localized: "Watch her desktop live, take over")) { app.showComputer = true },
            Plugin(id: "phone", icon: "iphone", title: "Lucina's phone",
                   detail: String(localized: "Watch her Android phone on tetris, take over")) { app.showPhone = true },
            Plugin(id: "callers", icon: "person.fill.questionmark", title: "Who called?",
                   detail: app.callers.extensionStatus == .disabled ? String(localized: "Turn on caller labels")
                       : String(localized: "Screen unknown numbers with Jev"),
                   isActive: app.callers.extensionStatus == .disabled) { app.showCallers = true },
            Plugin(id: "parcels", icon: "shippingbox", title: "Parcels",
                   detail: ParcelText.pluginDetail(parcels: app.parcels.hasLoaded ? app.parcels.parcels : nil)) { app.showParcels = true },
            Plugin(id: "qrSignIn", icon: "qrcode.viewfinder", title: "Scan QR code",
                   detail: String(localized: "Sign in another device")) { app.showQrSignIn = true },
            Plugin(id: "notes", icon: "doc.text", title: "Notes") { app.showNotes = true },
            Plugin(id: "vault", icon: "books.vertical", title: "Vault",
                   detail: String(localized: "Obsidian notes, on this phone")) { app.showVault = true },
            Plugin(id: "secrets", icon: "key.fill", title: "LucinaSecrets",
                   detail: String(localized: "Vault & Infisical backup")) { app.showSecrets = true },
            Plugin(id: "tasks", icon: "checkmark.circle", title: "Tasks") { app.showTasks = true },
            Plugin(id: "agents", icon: "terminal", title: "Agents",
                   detail: agentsDetail(app)) { app.showAgents = true },
            Plugin(id: "server", icon: "server.rack", title: "Server",
                   detail: ServerText.pluginDetail(app.server.overview),
                   isActive: app.server.overview?.overall == .crit) { app.showServer = true },
            Plugin(id: "countdown", icon: "hourglass", title: "Countdown",
                   detail: Countdown.visible(Countdown.pinned, fresher: [], now: Date()).first
                       .map { "\(Countdown.label($0, now: Date())) · \($0.title)" }) { app.showCountdowns = true },
            Plugin(id: "wardrobe", icon: "tshirt", title: "Wardrobe",
                   detail: String(localized: "Lucina's outfits")) { app.wardrobe.presented = true },
        ]
    }

    /// "2 need you" / "1 running" once the list has been loaded.
    @MainActor private static func agentsDetail(_ app: AppModel) -> String? {
        let needs = app.agents.items.filter { $0.bucket == .needsInput }.count
        if needs > 0 { return String(localized: "\(needs) need you") }
        let running = app.agents.items.filter { $0.bucket == .running }.count
        return running > 0 ? String(localized: "\(running) running") : String(localized: "Coding agents on nezopt")
    }
}

struct PluginsView: View {
    @Environment(AppModel.self) private var app
    @AppStorage(AdultPlugins.key) private var showAdult = true

    var body: some View {
        @Bindable var app = app
        ScrollView {
            StatGrid {
                ForEach(Plugin.all(app, showAdult: showAdult)) { plugin in
                    PluginCard(plugin: plugin)
                }
            }
            .padding(.horizontal, LucinaTokens.Space.gutter)
            .padding(.top, LucinaTokens.Space.sm)
            .padding(.bottom, LucinaTokens.Space.xxl)
        }
        .lucinaScreen("Plugins")
        // The Server card's status line ("All systems normal"): one look when the tab first shows.
        .task { if app.server.overview == nil, !AppModel.isUnitTestHost { await app.server.load() } }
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
}

/// One plugin: an icon in an accent circle, the name, and a status line.
struct PluginCard: View {
    let plugin: Plugin

    var body: some View {
        Button(action: plugin.open) {
            Card(spacing: 10) {
                Image(systemName: plugin.icon)
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(plugin.isActive ? Theme.onAccent : Theme.accent)
                    .frame(width: 44, height: 44)
                    .background(plugin.isActive ? Theme.accentFill : Theme.accentSoft, in: Circle())
                    .accessibilityHidden(true)
                Text(plugin.title)
                    .font(LucinaTokens.Fonts.headline)
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                Text(verbatim: plugin.detail ?? " ")
                    .font(LucinaTokens.Fonts.caption2)
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
            .contentShape(RoundedRectangle(cornerRadius: Theme.cornerRadius, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("plugin-\(plugin.id)")
    }
}
