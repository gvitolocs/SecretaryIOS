import SwiftUI

// Agents (docs/design/agents-app-overview.md §4): every agent and every run inside the horizon,
// grouped by the lead or coding agent that orchestrates them, from one read-only call. A row opens
// today's AgentDetailView; a server without the route shows its list in these same rows.

enum AgentColors {
    static func bucket(_ b: AgentBucket) -> Color {
        switch b {
        case .needsInput: Theme.warning
        case .failed: Theme.negative
        case .running: Theme.accent
        case .attention: Theme.positive
        case .done: Theme.textSecondary
        }
    }

    static func symbol(_ b: AgentBucket) -> String {
        switch b {
        case .needsInput: "hand.raised.fill"
        case .failed: "exclamationmark.triangle.fill"
        case .running: "play.circle.fill"
        case .attention: "checkmark.circle.fill"
        case .done: "circle"
        }
    }

    /// §4.3: the same colours the detail view and the Plugins card already use.
    static func row(_ state: AgentRowState) -> Color {
        switch state {
        case .needsInput: Theme.warning
        case .queued, .ended, .stopped, .unknown: Theme.textSecondary
        case .running: Theme.accent
        case .verifying, .merging: Theme.info
        case .succeeded: Theme.positive
        case .failed, .lost: Theme.negative
        }
    }

    static func symbol(_ state: AgentRowState) -> String {
        switch state {
        case .needsInput: "hand.raised.fill"
        case .queued: "clock"
        case .running: "play.circle.fill"
        case .verifying, .merging: "checkmark.seal"
        case .succeeded: "checkmark.circle.fill"
        case .ended, .unknown: "circle"
        case .failed: "exclamationmark.triangle.fill"
        case .lost: "questionmark.circle"
        case .stopped: "stop.circle"
        }
    }
}

/// Keeps the stream on while the screen is up and the app is active.
private struct AgentsLive: ViewModifier {
    let store: AgentsStore
    @Environment(\.scenePhase) private var phase

    func body(content: Content) -> some View {
        content.task(id: phase) {
            guard phase == .active else { return }
            store.retain()
            await withTaskCancellationHandler {
                try? await Task.sleep(for: .seconds(86_400))
            } onCancel: {
                Task { @MainActor in store.release() }
            }
        }
    }
}

extension View {
    func agentsLive(_ store: AgentsStore) -> some View { modifier(AgentsLive(store: store)) }
}

struct AgentsView: View {
    @Environment(AgentsStore.self) private var store
    @Environment(AgentsOverviewStore.self) private var overview
    @Environment(\.scenePhase) private var phase
    @State private var showAllFailures = false

    private static let watchKey = "agentsOverview"

    var body: some View {
        List {
            if showsStatusStrip { statusStrip }
            errorLine
            needsYouSection
            groupsSection
            fallbackSection
            failures
            footnotes
            if showsEmptyState { emptyState }
        }
        .lucinaList()
        .navigationTitle(Text("Agents"))
        .toolbar { toolbar }
        .refreshable { await overview.refresh() }
        .task {
            // The store fetches only while this screen is up and the app is front (§4.5).
            overview.setActive(true)
            await overview.refresh()
        }
        .task {
            // Without the stream the screen is a dashboard, not a chat: one look every 30 s (§4.5).
            while !Task.isCancelled {
                try? await Task.sleep(for: AgentsOverviewStore.pollInterval)
                if !store.isLive { await overview.refresh() }
            }
        }
        .onAppear { store.watch(Self.watchKey) { overview.noteStreamEvent($0) } }
        .onDisappear {
            store.stopWatching(Self.watchKey)
            overview.setActive(false)
        }
        .onChange(of: phase) { _, new in
            overview.setActive(new == .active)
            if new == .active { Task { await overview.refresh() } }
        }
        .onChange(of: store.isLive) { _, live in
            if live { Task { await overview.refresh() } }
        }
        .agentsLive(store)
        .accessibilityIdentifier("agentsList")
    }

    private var showsStatusStrip: Bool {
        overview.hasAnything && OverviewFilter.allCases.contains { $0.count(in: overview.counts) > 0 }
    }

    private var showsEmptyState: Bool {
        guard overview.loaded, overview.loadError == nil, overview.filter == nil else { return false }
        return overview.showsNothing
    }

    // MARK: - The sections of the list (§4.1)

    @ViewBuilder private var errorLine: some View {
        if let error = overview.loadError {
            Section { Text(verbatim: error).font(.footnote).foregroundStyle(Theme.negative) }
        }
    }

    /// §4.1 (2): the only section allowed above the groups, so nothing waits silently.
    @ViewBuilder private var needsYouSection: some View {
        if !overview.needsYou.isEmpty {
            rowSection(overview.needsYou, title: String(localized: "Needs you"), caption: nil, summary: nil, splitKinds: false)
        }
    }

    @ViewBuilder private var groupsSection: some View {
        Group {
            ForEach(overview.visibleGroups) { group in
                rowSection(group.rows,
                           title: group.title,
                           caption: group.caption,
                           summary: group.isLoose ? nil : group.summary,
                           splitKinds: true)
            }
            if let loose = overview.looseSection {
                rowSection(loose.rows,
                           title: String(localized: "Loose"),
                           caption: String(localized: "no lead, no session, no parent recorded"),
                           summary: nil,
                           splitKinds: true)
            }
        }
        .accessibilityIdentifier("agentsOverviewGroups")
    }

    /// A new app against an old daemon still shows something (§4.4).
    @ViewBuilder private var fallbackSection: some View {
        if overview.unavailable {
            Section { Text("This server doesn't offer Agents yet.").foregroundStyle(.secondary) }
            rowSection(overview.legacyRows, title: String(localized: "Agents"), caption: nil, summary: nil, splitKinds: false)
        }
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .topBarTrailing) {
            Menu {
                Toggle(isOn: Binding(get: { overview.showArchived },
                                     set: { on in Task { await overview.setArchived(on) } })) {
                    Label("Show archived", systemImage: "archivebox")
                }
            } label: {
                Image(systemName: overview.showArchived ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle")
            }
            .accessibilityLabel(Text("Filter"))
        }
        ToolbarItem(placement: .topBarLeading) {
            if overview.refreshing {
                ProgressView()
                    .controlSize(.small)
                    .accessibilityLabel(Text("Loading"))
            } else if store.isLive {
                Label("Live", systemImage: "dot.radiowaves.left.and.right")
                    .labelStyle(.iconOnly)
                    .foregroundStyle(Theme.positive)
                    .accessibilityLabel(Text("Live updates on"))
            }
        }
    }

    // MARK: - The status strip (§4.1 (1))

    private var statusStrip: some View {
        Section {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(OverviewFilter.allCases, id: \.self) { filter in
                        statusChip(filter)
                    }
                }
                .padding(.vertical, 2)
            }
            .accessibilityLabel(Text("Counts by state"))
        }
    }

    private func statusChip(_ filter: OverviewFilter) -> some View {
        let isOn = overview.filter == filter
        let count = filter.count(in: overview.counts)
        return Button { overview.toggle(filter) } label: {
            HStack(spacing: 6) {
                Text(verbatim: "\(count)")
                Text(verbatim: filter.label)
            }
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(isOn ? Theme.onAccent : Theme.text)
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background(isOn ? Theme.accentFill : Theme.field, in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(verbatim: "\(count) \(filter.label)"))
        .accessibilityAddTraits(isOn ? .isSelected : [])
    }

    // MARK: - Sections and rows (§4.1 (3)-(4), §4.2)

    /// One `Section` per group, in the daemon's order: the header carries the lead and the counts,
    /// the caption under it says who orchestrates and from what evidence. Runs come before agents.
    private func rowSection(_ rows: [AgentsRow], title: String, caption: String?, summary: String?, splitKinds: Bool) -> some View {
        let runs = rows.filter(\.isRun)
        let agents = rows.filter { !$0.isRun }
        return Section {
            if splitKinds, !runs.isEmpty, !agents.isEmpty {
                Section {
                    ForEach(runs) { AgentsRowCard(row: $0) }
                } header: {
                    Text("Runs")
                }
                Section {
                    ForEach(agents) { AgentsRowCard(row: $0) }
                } header: {
                    Text("Agents")
                }
            } else {
                ForEach(rows) { AgentsRowCard(row: $0) }
            }
        } header: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    Text(verbatim: title)
                    Spacer(minLength: 8)
                    if let summary { Text(verbatim: summary).font(.caption) }
                }
                if let caption {
                    Text(verbatim: caption).font(.caption).foregroundStyle(.secondary)
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityAddTraits(.isHeader)
        }
    }

    // MARK: - Failures (§4.1 (5))

    @ViewBuilder private var failures: some View {
        if !overview.failedRecently.isEmpty {
            let visible = showAllFailures ? overview.failedRecently : Array(overview.failedRecently.prefix(3))
            Section {
                ForEach(visible) { failure in
                    failureRow(failure)
                }
                if overview.failedRecently.count > 3 {
                    Button { showAllFailures.toggle() } label: {
                        Text(showAllFailures ? "Show less" : "Show more")
                    }
                }
            } header: {
                HStack(alignment: .firstTextBaseline) {
                    Text("Failed recently")
                    Text(verbatim: "(\(overview.failedRecently.count))")
                    Spacer(minLength: 0)
                }
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(.isHeader)
            }
        }
    }

    @ViewBuilder private func failureRow(_ failure: OverviewFailure) -> some View {
        if let agentId = failure.agentRef {
            NavigationLink {
                AgentDetailView(agentId: agentId, fallbackTitle: failure.headline)
            } label: {
                failureLines(failure)
            }
        } else {
            // A run with no agent has nowhere to go until RunDetailView (S11, §4.6).
            failureLines(failure)
        }
    }

    private func failureLines(_ failure: OverviewFailure) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: AgentColors.symbol(AgentRowState.failed))
                .font(.body)
                .foregroundStyle(Theme.negative)
                .frame(minWidth: 26, alignment: .leading)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: failure.headline).font(.body.weight(.medium))
                HStack(spacing: 6) {
                    if let what = failure.what?.trimmedNonEmpty { Text(verbatim: what) }
                    if let chip = failure.chip { Text(verbatim: chip) }
                    if let host = failure.host?.trimmedNonEmpty { Text(verbatim: host) }
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            Spacer(minLength: 8)
            if let when = AgentDates.relative(failure.when) {
                Text(verbatim: when).font(.caption).foregroundStyle(.tertiary)
            }
        }
        .padding(.vertical, 3)
        .accessibilityElement(children: .combine)
    }

    // MARK: - Footnotes (§4.4)

    @ViewBuilder private var footnotes: some View {
        if !truncatedNote.isEmpty || !overview.notices.isEmpty || overview.actionError != nil {
            Section {
                if !truncatedNote.isEmpty {
                    Text(verbatim: truncatedNote).font(.footnote).foregroundStyle(.secondary)
                }
                ForEach(overview.notices) { notice in
                    Text(verbatim: notice.message).font(.footnote).foregroundStyle(.secondary)
                }
                if let error = overview.actionError {
                    Text(verbatim: error).font(.footnote).foregroundStyle(Theme.negative)
                }
            }
        }
    }

    private var truncatedNote: String {
        let hidden = overview.truncated
        var parts: [String] = []
        if hidden.runs > 0 { parts.append("\(hidden.runs) \(String(localized: "more runs hidden"))") }
        if hidden.agents > 0 { parts.append("\(hidden.agents) \(String(localized: "more agents hidden"))") }
        if hidden.groups > 0 { parts.append("\(hidden.groups) \(String(localized: "more groups hidden"))") }
        guard !parts.isEmpty else { return "" }
        return parts.joined(separator: ", ") + " · " + String(localized: "pull to widen")
    }

    // MARK: - Empty (§4.4)

    private var emptyState: some View {
        Section {
            VStack(spacing: 8) {
                Image(systemName: "terminal").font(.largeTitle).foregroundStyle(Theme.accent).accessibilityHidden(true)
                Text(overview.showArchived ? "No archived agents" : "No agents in the last 3 days")
                    .font(.headline)
                    .multilineTextAlignment(.center)
                Text("Start one from Secretary Code or ask Lucina.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if !overview.showArchived {
                    Button { Task { await overview.setArchived(true) } } label: { Text("Show archived") }
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 24)
        }
    }
}

// MARK: - A row (§4.2)

struct AgentsRowCard: View {
    let row: AgentsRow
    @Environment(AgentsOverviewStore.self) private var overview
    @Environment(\.dynamicTypeSize) private var typeSize

    /// Line 3 is the first thing to go when the type gets big (§4.6). `DynamicTypeSize` has no
    /// `.accessibilityLarge` — that name belongs to `ContentSizeCategory`.
    private var showsNoteLine: Bool { !typeSize.isAccessibilitySize }

    var body: some View {
        Group {
            if let agentId = row.agentId {
                NavigationLink {
                    AgentDetailView(agentId: agentId, fallbackTitle: row.agentTitle)
                } label: {
                    lines
                }
            } else {
                lines
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) { swipe }
        .padding(.vertical, 3)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Text(verbatim: row.accessibilityLabel))
    }

    /// Stopping a run is S8's confirmed action; a swipe can only stop an agent (§4.6).
    @ViewBuilder private var swipe: some View {
        if let agentId = row.agentId {
            if row.rowState.isUnfinished {
                Button(role: .destructive) { Task { await overview.stop(agentId) } } label: {
                    Label("Stop", systemImage: "stop.circle")
                }
            }
            Button { Task { await overview.setArchived(agentId, true) } } label: {
                Label("Archive", systemImage: "archivebox")
            }
            .tint(Theme.textSecondary)
        }
    }

    private var lines: some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: AgentColors.symbol(row.rowState))
                .font(.body)
                .foregroundStyle(AgentColors.row(row.rowState))
                .frame(minWidth: 26, alignment: .leading)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                lineOne
                if !row.detailParts.isEmpty {
                    Text(verbatim: row.detailParts.joined(separator: " · "))
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                bottomLine
            }
            Spacer(minLength: 8)
        }
    }

    /// Line 1 plus the chip. The chip wraps under the title instead of truncating it (§4.6).
    private var lineOne: some View {
        let title = Text(verbatim: row.headline).font(.body.weight(.medium))
        return ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                title
                Spacer(minLength: 8)
                chip
            }
            VStack(alignment: .leading, spacing: 2) {
                title
                chip
            }
        }
    }

    @ViewBuilder private var chip: some View {
        if let chip = row.chip {
            Text(verbatim: chip)
                .font(.caption)
                .foregroundStyle(AgentColors.row(row.rowState))
                .fixedSize()
        }
    }

    /// Line 3; once the type is big the timestamp sits alone where line 3 was (§4.6).
    @ViewBuilder private var bottomLine: some View {
        if showsNoteLine, let note = row.activityLine {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: note)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer(minLength: 8)
                timestamp
            }
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Spacer(minLength: 0)
                timestamp
            }
        }
    }

    @ViewBuilder private var timestamp: some View {
        if let when = AgentDates.relative(row.timestamp) {
            Text(verbatim: when).font(.caption).foregroundStyle(.tertiary).fixedSize()
        }
    }
}
