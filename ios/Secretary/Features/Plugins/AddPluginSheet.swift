import SwiftUI
import UniformTypeIdentifiers

// "Add plugin": the three sources `POST /v1/plugins/install` takes (`plugins.rs::InstallRequest`) — a service on
// Lucina's machine, a public manifest read once at install, or a bundle of HTML the owner hands over. The
// server's own sentence is what a refusal shows: it is the one that says what was wrong with the address, the
// manifest or the id.

/// Installing, from URL and from bundle alike.
struct AddPluginSheet: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var source: Source = .lucina
    @State private var manifestURL = ""
    @State private var bundleName = ""
    @State private var bundleId = ""
    @State private var bundleVersion = "1.0"
    @State private var bundleHTML = ""
    @State private var pickingFile = false

    enum Source: String, CaseIterable, Identifiable {
        case lucina, url, bundle

        var id: String { rawValue }

        var title: LocalizedStringKey {
            switch self {
            case .lucina: return "On Lucina"
            case .url: return "From URL"
            case .bundle: return "Bundle"
            }
        }
    }

    /// An example, never a translated string.
    static let urlExample = "https://example.com/plugin.json"

    private var store: DynamicPluginsStore { app.dynamicPlugins }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Picker("Source", selection: $source) {
                        ForEach(Source.allCases) { Text($0.title).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }
                if let error = store.actionError {
                    Section {
                        ErrorBanner(message: error) { store.actionError = nil }
                            .listRowInsets(EdgeInsets())
                            .listRowBackground(Color.clear)
                    }
                }
                switch source {
                case .lucina: lucinaSection
                case .url: urlSection
                case .bundle: bundleSection
                }
            }
            .lucinaList()
            .navigationTitle("Add plugin")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
            .overlay(alignment: .bottom) {
                if store.isWorking {
                    ProgressView().controlSize(.large).padding(12)
                        .background(.regularMaterial, in: Capsule())
                }
            }
        }
        .lucinaSheet()
        .onAppear { store.actionError = nil }
        .task { if !store.hasLoaded { await store.load() } }
        // A picked `.html` file, read into the same field the owner would have pasted into.
        .fileImporter(isPresented: $pickingFile, allowedContentTypes: [.html]) { result in
            do {
                let url = try result.get()
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
                guard size <= DynamicPluginsAPI.maxBundleBytes else {
                    store.actionError = String(localized: "This bundle is bigger than the 1 MB the server keeps.")
                    return
                }
                bundleHTML = try String(contentsOf: url, encoding: .utf8)
                if bundleName.isEmpty { bundleName = url.deletingPathExtension().lastPathComponent }
                if bundleId.isEmpty { bundleId = PluginBundle.suggestedId(from: bundleName) }
            } catch {
                store.actionError = error.localizedDescription
            }
        }
    }

    // MARK: On Lucina

    private var lucinaSection: some View {
        Section {
            if store.catalog.isEmpty {
                Text(store.isLoading ? String(localized: "Asking Lucina what she has…") : String(localized: "Nothing on Lucina is waiting to be installed."))
                    .foregroundStyle(.secondary)
            } else {
                ForEach(store.offers) { offer in
                    HStack(alignment: .top, spacing: 10) {
                        OnlineDot(state: offer.online ? .online : .offline)
                            .padding(.top, 4)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(verbatim: offer.name).font(.headline)
                            if let version = offer.version, !version.isEmpty {
                                Text(verbatim: "v\(version)").font(.caption).foregroundStyle(.secondary)
                            }
                            if let description = offer.description, !description.isEmpty {
                                Text(verbatim: description).font(.subheadline).foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        Spacer(minLength: 8)
                        Button("Install") {
                            Task { @MainActor in if await store.installFromLucina(offer.id) { dismiss() } }
                        }
                        .buttonStyle(.bordered)
                        .disabled(store.isWorking)
                        .accessibilityIdentifier("install-\(offer.id)")
                    }
                    .padding(.vertical, 2)
                }
            }
        } footer: {
            Text("Her machine answers with what it offers; an offline Lucina simply lists nothing.")
        }
    }

    // MARK: From URL

    @ViewBuilder private var urlSection: some View {
        Section {
            TextField("Manifest address", text: $manifestURL)
                .keyboardType(.URL)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } footer: {
            VStack(alignment: .leading, spacing: 4) {
                Text("A public https address of a plugin manifest, read once when it is installed.")
                Text(verbatim: Self.urlExample).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
        }
        Section {
            Button {
                Task { @MainActor in if await store.installFromURL(manifestURL) { dismiss() } }
            } label: {
                Text("Install from this address")
            }
            .disabled(manifestURL.trimmingCharacters(in: .whitespaces).isEmpty || store.isWorking)
        }
    }

    // MARK: Bundle

    @ViewBuilder private var bundleSection: some View {
        Section {
            TextField("Name", text: $bundleName)
            TextField("Id (letters, digits and dashes)", text: $bundleId)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            TextField("Version", text: $bundleVersion)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } footer: {
            Text("Leave the id empty and the app makes one out of the name.")
        }
        Section {
            ZStack(alignment: .topLeading) {
                TextEditor(text: $bundleHTML)
                    .font(.system(.caption, design: .monospaced))
                    .frame(minHeight: 160)
                if bundleHTML.isEmpty {
                    Text("Paste the HTML of the bundle here")
                        .foregroundStyle(.secondary)
                        .padding(.top, 8)
                        .padding(.leading, 5)
                        .allowsHitTesting(false)
                }
            }
            Button {
                pickingFile = true
            } label: {
                Label("Pick an .html file", systemImage: "doc.badge.plus")
            }
            if !bundleHTML.isEmpty {
                Text(verbatim: ByteCountFormatter.string(fromByteCount: Int64(bundleHTML.utf8.count), countStyle: .file))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        } footer: {
            Text("The page is kept on the server and opened in a sandbox: no cookie and no address of its own survives.")
        }
        Section {
            Button {
                Task { @MainActor in
                    if await store.installBundle(name: bundleName, id: bundleId.isEmpty ? nil : bundleId,
                                                 version: bundleVersion, html: bundleHTML) { dismiss() }
                }
            } label: {
                Text("Install this bundle")
            }
            .disabled(bundleName.trimmingCharacters(in: .whitespaces).isEmpty || bundleHTML.isEmpty || store.isWorking)
        }
    }
}

/// The green, red or grey dot of an installed plugin's own service.
struct OnlineDot: View {
    let state: PluginOnlineState

    private var color: Color {
        switch state {
        case .online: return Theme.positive
        case .offline: return Theme.negative
        case .unknown: return Theme.textTertiary
        }
    }

    private var label: LocalizedStringKey {
        switch state {
        case .online: return "Online"
        case .offline: return "Offline"
        case .unknown: return "Not checked"
        }
    }

    var body: some View {
        Circle()
            .fill(color)
            .frame(width: 9, height: 9)
            .accessibilityLabel(label)
    }
}
