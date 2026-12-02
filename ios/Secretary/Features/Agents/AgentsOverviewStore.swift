import Foundation
import Observation

/// One row of the Agents screen: a run, an agent, or — on a server without the overview route —
/// today's list item, drawn in the same style (§4.4).
enum AgentsRow: Identifiable {
    case run(OverviewRun)
    case agent(OverviewAgent)
    case legacy(AgentListItem)

    var id: String {
        switch self {
        case let .run(run): return "run:\(run.id)"
        case let .agent(agent): return "agent:\(agent.id)"
        case let .legacy(item): return "item:\(item.id)"
        }
    }

    var rowState: AgentRowState {
        switch self {
        case let .run(run): return run.rowState
        case let .agent(agent): return agent.rowState
        case let .legacy(item): return AgentRowState(bucket: item.bucket, status: item.status)
        }
    }

    var headline: String {
        switch self {
        case let .run(run): return run.headline
        case let .agent(agent): return agent.headline
        case let .legacy(item): return item.displayTitle
        }
    }

    var chip: String? {
        switch self {
        case let .run(run): return run.chip
        case let .agent(agent): return agent.chip
        case let .legacy(item): return item.providerLine.isEmpty ? nil : item.providerLine
        }
    }

    var detailParts: [String] {
        switch self {
        case let .run(run): return run.detailParts
        case let .agent(agent): return agent.detailParts
        case let .legacy(item):
            var parts = [item.stateLabel]
            if item.external { parts.append(item.host ?? "mac") }
            return parts
        }
    }

    var activityLine: String? {
        switch self {
        case let .run(run): return run.activityLine
        case let .agent(agent): return agent.activityLine
        case .legacy: return nil
        }
    }

    var timestamp: String? {
        switch self {
        case let .run(run): return run.timestamp
        case let .agent(agent): return agent.updatedAt
        case let .legacy(item): return item.updatedAt
        }
    }

    /// Where the tap goes (§4.6): always an agent, and a run only when one is tied to it.
    var agentId: String? {
        switch self {
        case let .run(run): return run.agentId
        case let .agent(agent): return agent.id
        case let .legacy(item): return item.id
        }
    }

    var agentTitle: String { headline }

    /// The state as this row says it, queue position included: the VoiceOver sentence names it once.
    var stateWord: String {
        switch self {
        case let .run(run): return run.stateWord ?? rowState.label
        case .agent: return rowState.label
        case let .legacy(item): return item.stateLabel
        }
    }

    /// What belongs in NEEDS YOU (§4.1 (2)): a row that waits for the owner and can still be changed
    /// by the answer. A finished run with a permission left counting against it is neither.
    var waitsForOwner: Bool {
        guard rowState == .needsInput else { return false }
        if case let .run(run) = self, run.activityFinished { return false }
        return true
    }

    /// Runs and agents share one shape on the screen; only the sub-headers tell them apart (§4.1 (3)).
    var isRun: Bool {
        if case .run = self { return true }
        return false
    }

    /// The name beside the id: a run's title, when the row leads with its run id.
    var subtitleName: String? {
        guard case let .run(run) = self, let title = run.title?.trimmedNonEmpty, title != run.headline else { return nil }
        return title
    }

    /// What VoiceOver reads (§4.6): the state word from the label table, never the glyph alone, and
    /// said once — a queued run is "Queued · 2", not "Queued, Queued · 2".
    var accessibilityLabel: String {
        var parts: [String] = [headline]
        if let subtitleName { parts.append(subtitleName) }
        parts.append(stateWord)
        if let chip { parts.append(chip) }
        parts.append(contentsOf: detailParts.filter { $0 != stateWord })
        if let when = AgentDates.relative(timestamp) { parts.append(when) }
        return parts.joined(separator: ", ")
    }
}

/// A group as the screen draws it: its header, its caption, and the rows the filter leaves.
struct OverviewGroupSection: Identifiable {
    let group: OverviewGroup?
    let runs: [OverviewRun]
    let agents: [OverviewAgent]

    var id: String { group?.id ?? "loose" }
    var isLoose: Bool { group == nil }
    var isEmpty: Bool { runs.isEmpty && agents.isEmpty }
    var rows: [AgentsRow] { runs.map(AgentsRow.run) + agents.map(AgentsRow.agent) }

    var title: String {
        if isLoose { return String(localized: "Loose") }
        return group?.lead?.trimmedNonEmpty ?? group?.key ?? ""
    }

    /// The right of the header: "3 runs · 5 agents", counting what the filter leaves.
    var summary: String {
        "\(runs.count) \(String(localized: "Runs")) · \(agents.count) \(String(localized: "Agents"))"
    }

    /// nil for a `direct:` group, whose caption says what its rows already say (§4.1 (4)).
    var caption: String? {
        guard let group, group.kind != "direct" else { return nil }
        guard let orchestrator = group.orchestrator else { return String(localized: "no orchestrator recorded") }
        return orchestrator.caption()
    }
}

/// The Agents screen's store: `GET /v1/agents/overview`, the counts the status strip shows, the filter
/// a tap on a number sets, and the refresh policy of §4.5. A server that answers 404 keeps today's
/// `GET /v1/agents/items` and the screen draws those rows in the same style.
@Observable
@MainActor
final class AgentsOverviewStore {
    private(set) var payload: AgentsOverviewResponse?
    /// The list this server has instead of an overview.
    private(set) var fallbackItems: [AgentListItem] = []
    private(set) var loaded = false
    private(set) var refreshing = false
    /// The server has no `/v1/agents/overview` (404).
    private(set) var unavailable = false
    var loadError: String?
    /// What a failed swipe says (§4.4): the row keeps its state, the action says it did not happen.
    var actionError: String?
    /// The status-strip filter; nil shows everything.
    var filter: OverviewFilter?
    /// The archived tail asks with a wider horizon (§4.1 (6)).
    var showArchived = false
    /// The screen is up and the app is active. Nothing fetches without it: a debounced refetch armed
    /// by a stream frame would otherwise outlive the screen and keep asking for data nobody looks at.
    private(set) var active = false

    @ObservationIgnored var onTransportError: ((APIError) -> Void)?
    @ObservationIgnored private let api: () -> AgentsAPI?
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var lastFetch: Date?
    @ObservationIgnored private var refetchTask: Task<Void, Never>?
    /// A fetch was asked for while one was already running.
    @ObservationIgnored private var refetchQueued = false
    @ObservationIgnored let debounce: Duration
    /// Seconds, not a `Duration`: what the floor still owes is measured against the clock.
    @ObservationIgnored let floorSeconds: TimeInterval

    /// §4.5: one refetch per ten seconds of events, never two fetches inside twenty. A screen
    /// without the stream is a dashboard, not a chat: one look every thirty seconds.
    static let pollInterval: Duration = .seconds(30)
    static let horizonHours = 72
    static let archivedHorizonHours = 720

    // The literals repeat §4.5: a default argument cannot name a static member of the class
    // (`covariant 'Self' type cannot be referenced from a default argument expression`).
    init(api: @escaping () -> AgentsAPI?, debounce: Duration = .seconds(10), floorSeconds: TimeInterval = 20) {
        self.api = api
        self.debounce = debounce
        self.floorSeconds = floorSeconds
    }

    // MARK: - What the screen shows

    var counts: OverviewCounts {
        if let payload { return payload.counts }
        guard unavailable else { return OverviewCounts() }
        var counts = OverviewCounts()
        counts.agents = fallbackItems.count
        counts.needsInput = fallbackItems.filter { $0.bucket == .needsInput }.count
        counts.running = fallbackItems.filter { $0.bucket == .running }.count
        counts.failed = fallbackItems.filter { $0.bucket == .failed }.count
        return counts
    }

    var visibleGroups: [OverviewGroupSection] {
        (payload?.groups ?? []).map(section(for:)).filter { !$0.isEmpty }
    }

    var looseSection: OverviewGroupSection? {
        guard let loose = payload?.loose, !loose.isEmpty else { return nil }
        let runs = loose.runs.filter { matches($0.rowState) }
        let agents = loose.agents.filter { matches($0.rowState) }
        return runs.isEmpty && agents.isEmpty ? nil : OverviewGroupSection(group: nil, runs: runs, agents: agents)
    }

    /// Everything the groups hold that needs the owner, lifted out so nothing waits silently (§4.1 (2)).
    var needsYou: [AgentsRow] {
        guard filter == nil else { return [] }
        var rows: [AgentsRow] = []
        for group in payload?.groups ?? [] {
            rows.append(contentsOf: group.runs.map(AgentsRow.run))
            rows.append(contentsOf: group.agents.map(AgentsRow.agent))
        }
        if let loose = payload?.loose {
            rows.append(contentsOf: loose.runs.map(AgentsRow.run))
            rows.append(contentsOf: loose.agents.map(AgentsRow.agent))
        }
        rows.append(contentsOf: fallbackItems.map(AgentsRow.legacy))
        return rows.filter { $0.waitsForOwner }
    }

    var legacyRows: [AgentsRow] { fallbackItems.filter { matches($0.overviewRowState) }.map(AgentsRow.legacy) }

    /// The Plugins card line: the same counts the status strip shows, or nil when this screen has
    /// never loaded — then the card reads the list it has, as it does today.
    var pluginLine: String? {
        guard hasAnything else { return nil }
        let needs = OverviewFilter.needsInput.count(in: counts)
        if needs > 0 { return String(localized: "\(needs) need you") }
        return counts.running > 0 ? String(localized: "\(counts.running) running") : String(localized: "Coding agents on nezopt")
    }

    /// A notice with no sentence is not a footnote (§4.4).
    var notices: [OverviewNotice] { payload?.notices.filter { $0.message.trimmedNonEmpty != nil } ?? [] }
    var truncated: OverviewTruncated { payload?.truncated ?? OverviewTruncated() }
    var failedRecently: [OverviewFailure] { payload?.failedRecently ?? [] }
    var hasAnything: Bool { payload != nil || !fallbackItems.isEmpty }

    /// §4.4: the screen has an answer but nothing to draw — the empty state speaks instead of a blank
    /// list. A failed run is something to draw, so the strip below counts here too.
    var showsNothing: Bool {
        visibleGroups.isEmpty && looseSection == nil && legacyRows.isEmpty && failedRecently.isEmpty
    }

    private func matches(_ state: AgentRowState) -> Bool {
        guard let filter else { return true }
        return filter.matches(state)
    }

    private func section(for group: OverviewGroup) -> OverviewGroupSection {
        OverviewGroupSection(group: group,
                             runs: group.runs.filter { matches($0.rowState) },
                             agents: group.agents.filter { matches($0.rowState) })
    }

    // MARK: - Fetch

    /// The view says when it is on screen and when the app is in the foreground. Leaving either one
    /// kills the refetch the stream armed: a screen nobody sees asks for nothing.
    func setActive(_ on: Bool) {
        active = on
        guard !on else { return }
        refetchTask?.cancel()
        refetchTask = nil
    }

    func refresh() async {
        guard active, api() != nil else { return }
        // An action that lands while a fetch is underway asks for one more round when it ends, so a
        // stopped or archived row never waits for the next poll to show what just happened.
        if refreshing { refetchQueued = true; return }
        refreshing = true
        defer { refreshing = false }
        repeat {
            refetchQueued = false
            await fetchOnce()
        } while refetchQueued && active
    }

    private func fetchOnce() async {
        guard let api = api() else { return }
        generation += 1
        let mine = generation
        do {
            let next = try await api.overview(horizon: showArchived ? Self.archivedHorizonHours : Self.horizonHours)
            guard mine == generation else { return }
            payload = next
            fallbackItems = []
            unavailable = false
            loaded = true
            loadError = nil
            lastFetch = Date()
        } catch {
            guard mine == generation else { return }
            let e = APIError.wrap(error)
            if e.endsSession { onTransportError?(e) }
            lastFetch = Date()
            guard e.status == 404 else {
                // The screen keeps the payload it has and says what went wrong (§4.4).
                loadError = e.userMessage
                return
            }
            unavailable = true
            await loadFallback(api)
        }
    }

    /// A new app against an old daemon still shows something (§4.4).
    private func loadFallback(_ api: AgentsAPI) async {
        do {
            let list = try await api.list(archived: showArchived)
            fallbackItems = list
            loaded = true
            loadError = nil
        } catch {
            let e = APIError.wrap(error)
            if e.status == 404 { loadError = nil } else { loadError = e.userMessage }
        }
    }

    func setArchived(_ on: Bool) async {
        guard on != showArchived else { return }
        showArchived = on
        payload = nil
        fallbackItems = []
        loaded = false
        await refresh()
    }

    func toggle(_ next: OverviewFilter) {
        filter = filter == next ? nil : next
    }

    // MARK: - Row actions (§4.6)

    /// The swipe stops an agent, never a run: stopping a run is S8's confirmed action.
    func stop(_ agentId: String) async {
        guard let api = api() else { return }
        do {
            try await api.stop(agentId)
            actionError = nil
            await refresh()
        } catch {
            actionError = APIError.wrap(error).userMessage
        }
    }

    func setArchived(_ agentId: String, _ archive: Bool) async {
        guard let api = api() else { return }
        do {
            if archive { try await api.archive(agentId) } else { try await api.unarchive(agentId) }
            actionError = nil
            await refresh()
        } catch {
            actionError = APIError.wrap(error).userMessage
        }
    }

    // MARK: - Refresh policy (§4.5)

    /// A frame off the stream. Only `stream.reset` and an `agent_state` for an agent the payload
    /// already holds are worth a fetch, and two of them are still one fetch.
    func noteStreamEvent(_ event: AgentBusEvent) {
        switch event {
        case .reset:
            schedule()
        case let .state(snapshot):
            if knows(snapshot.id) || !loaded { schedule() }
        default:
            break
        }
    }

    private func knows(_ agentId: String) -> Bool {
        payload?.agentIds.contains(agentId) ?? fallbackItems.contains { $0.id == agentId }
    }

    private func schedule() {
        guard active, refetchTask == nil else { return }
        let wait = max(debounce, floorRemaining())
        refetchTask = Task { [weak self] in
            try? await Task.sleep(for: wait)
            guard !Task.isCancelled, let self, self.active else { return }
            self.refetchTask = nil
            await self.refresh()
        }
    }

    private func floorRemaining() -> Duration {
        guard let lastFetch, floorSeconds > 0 else { return .zero }
        let elapsed = Date().timeIntervalSince(lastFetch)
        return elapsed < floorSeconds ? .seconds(floorSeconds - elapsed) : .zero
    }

    func reset() {
        refetchTask?.cancel()
        refetchTask = nil
        refetchQueued = false
        active = false
        payload = nil
        fallbackItems = []
        loaded = false
        refreshing = false
        unavailable = false
        loadError = nil
        actionError = nil
        filter = nil
        showArchived = false
        lastFetch = nil
        generation += 1
    }
}

private extension AgentListItem {
    var overviewRowState: AgentRowState { AgentRowState(bucket: bucket, status: status) }
}
