import SwiftUI
import UniformTypeIdentifiers

// Installing a plugin that is not on Lucina (`plugins.rs::InstallRequest`): a public manifest read once at
// install, or a bundle of HTML the owner hands over. The store's "+" picks which of the two, so the sheet shows
// one form. The server's own sentence is what a refusal shows: it is the one that says what was wrong with the
// address, the manifest or the id.

/// Installing from an address, or from a bundle.
struct AddPluginSheet: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    /// Which of the two forms the "+" asked for.
    var source: Source = .url
    @State private var manifestURL = ""
    @State private var bundleName = ""
    @State private var bundleId = ""
    @State private var bundleVersion = "1.0"
    @State private var bundleHTML = ""
    @State private var pickingFile = false

    enum Source: String, CaseIterable, Identifiable {
        case url, bundle

        var id: String { rawValue }

        var title: LocalizedStringKey {
            switch self {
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
                if let error = store.actionError {
                    Section {
                        ErrorBanner(message: error) { store.actionError = nil }
                            .listRowInsets(EdgeInsets())
                            .listRowBackground(Color.clear)
                    }
                }
                switch source {
                case .url: urlSection
                case .bundle: bundleSection
                }
            }
            .lucinaList()
            .navigationTitle(source.title)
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
