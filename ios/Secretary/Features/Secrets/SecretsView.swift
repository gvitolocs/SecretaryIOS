import SwiftUI

// LucinaSecrets (owner, 2026-12-09): his own vault, with Infisical (lubmi) kept as the synchronized
// backup. `/v1/secrets/catalog` and `/v1/secrets/names` answer projects, environments, folders and key
// names — values never come back, so nothing here can show one. The only value this screen ever holds is
// the new one the owner is typing: a SecureField, sent once in the body of `POST /v1/secrets` after he
// confirms it, cleared when the sheet closes and when the app goes to the background.

// MARK: - Names

struct SecretKeyRow: Decodable, Sendable { let key: String }

/// One folder's subfolders and key names.
struct SecretNameList: Decodable, Sendable {
    let folders: [String]?
    let secrets: [SecretKeyRow]?
}

extension SecretaryAPI {
    func secretNames(project: String, environment: String, path: String) async throws -> SecretNameList {
        try await client.get("/v1/secrets/names", query: [
            URLQueryItem(name: "project", value: project),
            URLQueryItem(name: "environment", value: environment),
            URLQueryItem(name: "path", value: path),
        ])
    }
}

/// The key a sheet writes, with the place it belongs to. A name, never a value.
struct SecretTarget: Identifiable, Hashable {
    /// Empty for a key that does not exist yet.
    let key: String
    let projectId: String
    let projectName: String
    let environment: String
    let path: String

    var isNew: Bool { key.isEmpty }
    var id: String { "\(projectId)|\(environment)|\(path)|\(key)" }
}

// MARK: - The screen

struct SecretsView: View {
    @Environment(AppModel.self) private var app

    @State private var projects: [SecretProject]?
    @State private var projectId: String?
    @State private var environment: String?
    @State private var path = "/"
    @State private var names: SecretNameList?
    @State private var filter = ""
    @State private var loadError: String?
    @State private var target: SecretTarget?
    @State private var showNewProject = false

    private var project: SecretProject? { projects?.first { $0.id == projectId } }
    private var folders: [String] { (names?.folders ?? []).sorted { $0.localizedCaseInsensitiveCompare($1) == .orderedAscending } }

    /// Key names only, filtered by what he typed.
    private var keys: [String] {
        (names?.secrets ?? []).map(\.key)
            .filter { filter.isEmpty || $0.localizedCaseInsensitiveContains(filter) }
            .sorted { $0.localizedCaseInsensitiveCompare($1) == .orderedAscending }
    }

    var body: some View {
        List {
            Section {
                statusLine
            }
            .listRowBackground(Color.clear)
            .listRowSeparator(.hidden)

            Section("Where") {
                placePickers
                folderRow
            }

            Section("In this folder") {
                if let names {
                    ForEach(folders, id: \.self) { folder in
                        Button { enter(folder) } label: {
                            Label(folder, systemImage: "folder").font(.body.monospaced())
                        }
                        .accessibilityIdentifier("secretFolder-\(folder)")
                    }
                    ForEach(keys, id: \.self) { key in
                        Button { target = SecretTarget(key: key, projectId: projectId ?? "", projectName: project?.name ?? "",
                                                      environment: environment ?? "", path: path) } label: {
                            HStack {
                                Text(verbatim: key).font(.body.monospaced())
                                Spacer(minLength: 0)
                                Text("Rotate").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        .accessibilityIdentifier("secretKey-\(key)")
                    }
                    if folders.isEmpty && keys.isEmpty {
                        Text(filter.isEmpty ? "No secrets in this folder yet" : "No key matches \"\(filter)\"")
                            .font(.subheadline).foregroundStyle(.secondary)
                    }
                } else if loadError == nil {
                    ProgressView()
                }
            }
        }
        .lucinaList()
        .navigationTitle(Text("LucinaSecrets"))
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    target = SecretTarget(key: "", projectId: projectId ?? "", projectName: project?.name ?? "",
                                          environment: environment ?? "", path: path)
                } label: {
                    Label("Add secret", systemImage: "plus")
                }
                .disabled(project == nil || environment == nil)
                .accessibilityIdentifier("secretsAdd")
            }
            ToolbarItem(placement: .topBarLeading) {
                Button { showNewProject = true } label: {
                    Label("New project", systemImage: "folder.badge.plus")
                }
            }
        }
        .searchable(text: $filter, placement: .navigationBarDrawer(displayMode: .always), prompt: Text("Filter key names"))
        .refreshable { await load() }
        .task { await load() }
        .onChange(of: projectId) { _, _ in path = "/"; Task { await loadNames() } }
        .onChange(of: environment) { _, _ in path = "/"; Task { await loadNames() } }
        .onChange(of: path) { _, _ in Task { await loadNames() } }
        .sheet(item: $target) { one in
            SecretRotateSheet(target: one) { Task { await loadNames() } }
        }
        .sheet(isPresented: $showNewProject) {
            SecretNewProjectSheet { name in Task { await createdProject(named: name) } }
        }
    }

    private var statusLine: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "lock.shield.fill").foregroundStyle(Theme.accent)
            Text("LucinaSecrets · Primary vault synced with Infisical backup")
                .font(LucinaTokens.Fonts.caption2)
                .foregroundStyle(Theme.textSecondary)
            Spacer(minLength: 0)
        }
        .accessibilityIdentifier("secretsStatus")
    }

    @ViewBuilder private var placePickers: some View {
        if let projects {
            Picker("Project", selection: Binding(get: { projectId ?? "" }, set: { pick($0) })) {
                ForEach(projects) { Text($0.name).tag($0.id) }
            }
            .pickerStyle(.menu)
            Picker("Environment", selection: Binding(get: { environment ?? "" }, set: { environment = $0 })) {
                ForEach(project?.environments ?? [], id: \.slug) { Text($0.slug).tag($0.slug) }
            }
            .pickerStyle(.menu)
        } else if loadError != nil {
            Button("Try again") { Task { await load() } }.font(.subheadline.weight(.semibold))
        } else {
            ProgressView()
        }
    }

    private var folderRow: some View {
        HStack {
            Text(verbatim: path).font(.body.monospaced()).foregroundStyle(.secondary)
            Spacer(minLength: 0)
            if path != "/" {
                Button("Up") { path = parent(of: path) }
                    .font(.subheadline.weight(.semibold))
                    .accessibilityIdentifier("secretsUp")
            }
        }
    }

    private func pick(_ id: String) {
        projectId = id
        let slugs = projects?.first { $0.id == id }?.environments.map(\.slug) ?? []
        environment = slugs.contains("prod") ? "prod" : slugs.first
    }

    private func enter(_ folder: String) {
        guard let next = SecretFolder.normalize("\(path == "/" ? "" : path)/\(folder)") else { return }
        path = next
    }

    /// "/a/b" -> "/a", "/a" -> "/".
    private func parent(of path: String) -> String {
        let parts = path.split(separator: "/").dropLast().map(String.init)
        return parts.isEmpty ? "/" : "/" + parts.joined(separator: "/")
    }

    /// Catalog and folder together: what the first look and a pull to refresh both do.
    private func load() async {
        loadError = nil
        do {
            let list = try await app.api.secretCatalog()
            projects = list
            if projectId == nil || !list.contains(where: { $0.id == projectId }) {
                projectId = list.first?.id
                environment = project?.environments.first?.slug
            }
            await loadNames()
        } catch {
            loadError = APIError.wrap(error).userMessage
        }
    }

    private func loadNames() async {
        guard let projectId, let environment else { names = nil; return }
        do {
            names = try await app.api.secretNames(project: projectId, environment: environment, path: path)
        } catch {
            names = nil
            loadError = APIError.wrap(error).userMessage
        }
    }

    /// The project he made: reload the catalog and show the new one.
    private func createdProject(named name: String) async {
        projects = nil
        projectId = nil
        await load()
        if let hit = projects?.first(where: { $0.name.localizedCaseInsensitiveCompare(name) == .orderedSame }) {
            pick(hit.id)
            await loadNames()
        }
    }
}

// MARK: - One key, one new value

/// The sheet behind "Add secret" and behind an existing key ("Rotate"). The value lives in this view's
/// state only: it is never read back, never shown again and never leaves in a log or a notification.
private struct SecretRotateSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(AppModel.self) private var app
    @Environment(\.scenePhase) private var scenePhase

    let target: SecretTarget
    let onSaved: () -> Void

    @State private var name = ""
    @State private var value = ""
    @State private var saving = false
    @State private var error: String?
    @FocusState private var focused: Bool

    private var key: String { target.isNew ? name.trimmingCharacters(in: .whitespacesAndNewlines) : target.key }
    private var replacing: Bool { !target.isNew }
    private var ready: Bool {
        SecretName.isValid(key) && !value.isEmpty && value.utf8.count <= 65_536 && !saving
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if target.isNew {
                        EditableKeyRow(name: $name)
                    } else {
                        HStack {
                            Text("Key")
                            Spacer(minLength: 0)
                            Text(verbatim: target.key).font(.body.monospaced()).foregroundStyle(.secondary)
                        }
                    }
                    HStack {
                        Text("Where")
                        Spacer(minLength: 0)
                        Text(verbatim: "\(target.projectName) / \(target.environment) / \(target.path)")
                            .font(.caption.monospaced()).foregroundStyle(.secondary)
                    }
                }
                Section {
                    SecureField("New value", text: $value)
                        .textContentType(nil)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .focused($focused)
                        .disabled(saving)
                        .accessibilityLabel(Text("New value of \(key.isEmpty ? String(localized: "the secret") : key)"))
                        .accessibilityIdentifier("secretRotateValue")
                    if replacing {
                        Label("This replaces the current value of \(target.key).", systemImage: "exclamationmark.triangle.fill")
                            .font(.caption).foregroundStyle(.orange)
                    }
                    Text("The value goes to the vault in this request and nowhere else. It is cleared when this sheet closes.")
                        .font(.caption).foregroundStyle(.secondary)
                    if let error { Text(error).font(.caption).foregroundStyle(.red) }
                }
            }
            .privacySensitive()
            .navigationTitle(target.isNew ? String(localized: "Add secret") : String(localized: "Rotate \(target.key)"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dropAndClose() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(saving ? String(localized: "Saving…") : (replacing ? String(localized: "Replace") : String(localized: "Save"))) {
                        Task { await save() }
                    }
                    .font(.body.weight(.semibold))
                    .disabled(!ready || saving)
                    .accessibilityIdentifier("secretRotateSave")
                }
            }
            .onAppear { if !target.isNew { focused = true } }
            .onDisappear { value = "" }
            .onChange(of: scenePhase) { _, phase in if phase != .active { value = "" } }
        }
        .presentationDetents([.medium, .large])
    }

    private func dropAndClose() {
        value = ""
        dismiss()
    }

    /// The one place a value leaves the phone: this body, once, with `confirmed` already in it.
    private func save() async {
        guard ready else { return }
        saving = true
        error = nil
        defer { saving = false }
        do {
            _ = try await app.api.saveSecret(name: key, project: target.projectId, environment: target.environment,
                                             path: target.path, overwrite: replacing, value: value, held: nil, request: nil)
            value = ""
            onSaved()
            dismiss()
        } catch {
            let api = APIError.wrap(error)
            self.error = api.code == "exists"
                ? String(localized: "\(key) already exists here. Choose the key in the list to replace it.")
                : api.userMessage
        }
    }
}

/// The name of a new key: monospaced, spaces become underscores, never a suggestion.
private struct EditableKeyRow: View {
    @Binding var name: String

    var body: some View {
        TextField("Name", text: $name, prompt: Text(verbatim: "OPENAI_API_KEY"))
            .font(.body.monospaced())
            .textInputAutocapitalization(.characters)
            .autocorrectionDisabled()
            .onChange(of: name) { _, new in
                let cleaned = new.replacingOccurrences(of: " ", with: "_")
                if cleaned != new { name = cleaned }
            }
    }
}

private struct SecretNewProjectSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(AppModel.self) private var app

    let onCreated: (String) -> Void

    @State private var name = ""
    @State private var creating = false
    @State private var error: String?

    private var cleanName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Project name", text: $name)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    Text("Agents and services get no access to a new project until you say so.")
                        .font(.caption).foregroundStyle(.secondary)
                    if let error { Text(error).font(.caption).foregroundStyle(.red) }
                }
            }
            .navigationTitle(String(localized: "New LucinaSecrets project"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button(creating ? String(localized: "Creating…") : String(localized: "Create project")) {
                        Task { await create() }
                    }
                    .font(.body.weight(.semibold))
                    .disabled(creating || cleanName.isEmpty)
                }
            }
        }
        .presentationDetents([.medium])
    }

    private func create() async {
        creating = true
        error = nil
        defer { creating = false }
        let named = cleanName
        do {
            try await app.api.createSecretProject(named)
            onCreated(named)
            dismiss()
        } catch {
            self.error = APIError.wrap(error).userMessage
        }
    }
}
