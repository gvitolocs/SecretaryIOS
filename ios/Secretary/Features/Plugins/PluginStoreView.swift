import SwiftUI

// The store, as one more app (owner, 2026-12-11): one list of everything Lucina has — the built-in apps, what
// her machine offers, what the owner installed — each row an icon, a name and one button. Nothing describes a
// row; only an error says anything else. Installing from an address or a bundle is the "+" in the toolbar.

/// The one button a store row carries. The English words are the keys of the string table.
enum StoreRowAction: String, Equatable {
    /// An app that is already here: a tap opens it.
    case installed = "Installed"
    /// An offer on Lucina that is not in yet: a tap installs it.
    case get = "Get"
    /// An offer that came in: a tap opens its page.
    case open = "Open"

    var title: LocalizedStringKey { LocalizedStringKey(rawValue) }
}

/// One row of the store list.
struct StoreRow: Identifiable {
    let id: String
    let icon: String
    let action: StoreRowAction
    /// The built-in app, when this row is one.
    var builtin: Plugin?
    /// The plugin installed on the gateway, when this row is one: it opens in a pane and can be removed.
    var plugin: DynamicPlugin?
    /// The offer on Lucina's machine, when this row is one: a tap installs it.
    var offer: LucinaPluginOffer?

    /// The name as the server wrote it. A built-in has its own, in the string table.
    var name: String { plugin?.name ?? offer?.name ?? "" }
}

struct PluginStoreView: View {
    @Environment(AppModel.self) private var app
    @AppStorage(AdultPlugins.key) private var showAdult = true
    /// The form the "+" asked for.
    @State private var adding: AddPluginSheet.Source?
    /// The plugin whose pane is pushed. The grid owns it, and with it the stack's one `DynamicPlugin`
    /// destination: the store pushes onto itself rather than registering the same route twice.
    @Binding var openPlugin: DynamicPlugin?
    /// The plugin a swipe asked to remove.
    @State private var removing: DynamicPlugin?

    private var store: DynamicPluginsStore { app.dynamicPlugins }

    var body: some View {
        List {
            if let failure = store.loadError {
                banner(failure) { store.loadError = nil }
            }
            if let failure = store.actionError {
                banner(failure) { store.actionError = nil }
            }
            ForEach(entries) { row in
                rowView(row)
                    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                        if let plugin = row.plugin {
                            Button("Remove", systemImage: "trash", role: .destructive) { removing = plugin }
                        }
                    }
            }
        }
        .lucinaList()
        .refreshable { await store.load() }
        .task { if !AppModel.isUnitTestHost, !store.hasLoaded { await store.load() } }
        .navigationTitle("Store")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .primaryAction) { addButton } }
        .sheet(item: $adding) { AddPluginSheet(source: $0) }
        .modifier(ConfirmPluginRemoval(removing: $removing) { removeNow($0) })
    }

    private var entries: [StoreRow] {
        PluginStoreView.rows(builtins: Plugin.all(app, showAdult: showAdult),
                             installed: store.installed, catalog: store.catalog)
    }

    private func banner(_ message: String, dismiss: @escaping () -> Void) -> some View {
        ErrorBanner(message: message, onDismiss: dismiss)
            .listRowInsets(EdgeInsets())
            .listRowBackground(Color.clear)
    }

    private var addButton: some View {
        Menu {
            Button { adding = .url } label: { Label("From URL", systemImage: "link") }
            Button { adding = .bundle } label: { Label("Bundle", systemImage: "doc.text") }
        } label: {
            Label("Add plugin", systemImage: "plus")
        }
        .accessibilityIdentifier("store-add")
    }

    private func rowView(_ row: StoreRow) -> some View {
        HStack(spacing: LucinaTokens.Space.md) {
            Image(systemName: row.icon)
                .font(.body.weight(.semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 30, height: 30)
                .background(Theme.accentSoft, in: Circle())
                .accessibilityHidden(true)
                .overlay(alignment: .bottomTrailing) {
                    if let plugin = row.plugin, store.onlineState(of: plugin) == .offline {
                        Circle()
                            .fill(Theme.textTertiary)
                            .frame(width: 8, height: 8)
                            .overlay(Circle().stroke(Theme.page, lineWidth: 2))
                            .accessibilityLabel("Offline")
                    }
                }
            name(for: row)
            Spacer(minLength: LucinaTokens.Space.sm)
            Button { tap(row) } label: {
                Text(row.action.title)
            }
            .buttonStyle(.bordered)
            // Only an install waits on the server: opening an app that is already here never does.
            .disabled(row.offer != nil && store.isWorking)
            .accessibilityIdentifier("store-row-" + row.id)
        }
        .padding(.vertical, LucinaTokens.Space.xs)
    }

    @ViewBuilder private func name(for row: StoreRow) -> some View {
        if let title = row.builtin?.title {
            Text(title).font(LucinaTokens.Fonts.headline).foregroundStyle(Theme.text)
        } else {
            Text(verbatim: row.name).font(LucinaTokens.Fonts.headline).foregroundStyle(Theme.text).lineLimit(1)
        }
    }

    private func tap(_ row: StoreRow) {
        if let plugin = row.plugin {
            openPlugin = plugin
        } else if let builtin = row.builtin {
            builtin.open()
        } else if let offer = row.offer {
            Task { @MainActor in await store.installFromLucina(offer.id) }
        }
    }

    private func removeNow(_ plugin: DynamicPlugin) {
        Task { @MainActor in await store.remove(id: plugin.id) }
    }

    // MARK: - The rows, spelled out so they can be checked without a server

    /// Every app in one list: the built-ins, what the owner installed, then what Lucina still offers. An offer
    /// that is already in is the installed row it became, not a row of its own, and an id the gateway gives twice
    /// stays one row: the list wants its ids apart.
    static func rows(builtins: [Plugin], installed: [DynamicPlugin], catalog: [LucinaPluginOffer]) -> [StoreRow] {
        let every = builtins.map { StoreRow(id: $0.id, icon: $0.icon, action: .installed, builtin: $0) }
            + installed.map { plugin in
                StoreRow(id: plugin.id, icon: Plugin.glyph(for: plugin),
                         action: PluginStoreView.action(for: plugin), plugin: plugin)
            }
            + catalog.filter { !$0.installed }.map { offer in
                StoreRow(id: offer.id, icon: "puzzlepiece.extension", action: .get, offer: offer)
            }
        var seen = Set<String>()
        return every.filter { seen.insert($0.id).inserted }
    }

    /// The button of an installed plugin: a service on Lucina came from a "Get" and is opened; anything else the
    /// owner put on the gateway is one she has, like a built-in.
    static func action(for plugin: DynamicPlugin) -> StoreRowAction { plugin.isLucina ? .open : .installed }
}

/// The one confirmation a removal asks for, whether it came from a tile or a swipe.
struct ConfirmPluginRemoval: ViewModifier {
    @Binding var removing: DynamicPlugin?
    let confirm: (DynamicPlugin) -> Void

    func body(content: Content) -> some View {
        content
            .confirmationDialog("Remove this plugin?", isPresented: shown, titleVisibility: .visible) {
                Button("Remove plugin", role: .destructive) { removeOne() }
                Button("Cancel", role: .cancel) { removing = nil }
            } message: {
                Text("The server forgets it too.")
            }
    }

    private var shown: Binding<Bool> {
        Binding(get: { removing != nil }, set: { if !$0 { removing = nil } })
    }

    private func removeOne() {
        guard let plugin = removing else { return }
        removing = nil
        confirm(plugin)
    }
}
