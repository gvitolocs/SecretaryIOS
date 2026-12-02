import Foundation

// The payload of `GET /v1/agents/overview` (docs/design/agents-app-overview.md §3.2): every agent and
// every run inside the horizon, grouped by the lead or coding agent that orchestrates them.
//
// Decoded the way `AgentListResponse` is: a field a newer daemon adds, an element this build cannot
// read, or a key the daemon never sends, must never hide the screen. A key the server has not started
// to send stays `nil` (unknown) rather than an empty list (nothing), §3.4.

// MARK: - Row state

/// The seven `activity` values the daemon maps its fourteen `WorkState`s onto (§3.2).
enum AgentActivity: String, Sendable {
    case queued, running, succeeded, ended, failed, lost, stopped
}

/// What a row is coloured and labelled by (§4.3): the activity, plus what an agent's bucket and a
/// lane's own word add.
enum AgentRowState: String, Sendable, Equatable {
    case needsInput, queued, running, verifying, merging, succeeded, ended, failed, lost, stopped, unknown

    /// An agent row: its bucket, with an errored status winning over a friendly bucket.
    init(bucket: AgentBucket, status: AgentStatus) {
        switch bucket {
        case .needsInput: self = .needsInput
        case .failed: self = .failed
        case .running: self = status == .error ? .failed : .running
        case .attention: self = .succeeded
        case .done: self = status == .error ? .failed : .ended
        }
    }

    /// A run row: `activity`, unless the lane's own word says it is checking or landing.
    init(activity: AgentActivity?, laneState: String?, state: String?, waitingPermission: Int) {
        if waitingPermission > 0 { self = .needsInput; return }
        let words = [laneState, state].compactMap { $0?.lowercased() }
        if words.contains("verifying") || words.contains("verify") { self = .verifying; return }
        if words.contains("merging") || words.contains("merge") { self = .merging; return }
        switch activity {
        case .queued: self = .queued
        case .running: self = .running
        case .succeeded: self = .succeeded
        case .ended: self = .ended
        case .failed: self = .failed
        case .lost: self = .lost
        case .stopped: self = .stopped
        case nil: self = .unknown
        }
    }

    var label: String {
        switch self {
        case .needsInput: return String(localized: "Needs you")
        case .queued: return String(localized: "Queued")
        case .running: return String(localized: "Running")
        case .verifying: return String(localized: "Verifying")
        case .merging: return String(localized: "Merging")
        case .succeeded: return String(localized: "Succeeded")
        case .ended: return String(localized: "Ended with nothing left")
        case .failed: return String(localized: "Failed")
        case .lost: return String(localized: "Lost")
        case .stopped: return String(localized: "Stopped")
        case .unknown: return String(localized: "Idle")
        }
    }

    /// Not done: still occupying the machine or still waiting for someone.
    var isUnfinished: Bool {
        switch self {
        case .needsInput, .queued, .running, .verifying, .merging: return true
        case .succeeded, .ended, .failed, .lost, .stopped, .unknown: return false
        }
    }
}

// MARK: - Counts, bounds, notices

struct OverviewCounts: Decodable, Sendable, Equatable {
    var groups = 0
    var runs = 0
    var agents = 0
    var needsInput = 0
    var running = 0
    var queued = 0
    var failed = 0
    var waitingPermission = 0
    var costUsd = 0.0

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        groups = c.lenientInt(.groups) ?? 0
        runs = c.lenientInt(.runs) ?? 0
        agents = c.lenientInt(.agents) ?? 0
        needsInput = c.lenientInt(.needsInput) ?? 0
        running = c.lenientInt(.running) ?? 0
        queued = c.lenientInt(.queued) ?? 0
        failed = c.lenientInt(.failed) ?? 0
        waitingPermission = c.lenientInt(.waitingPermission) ?? 0
        costUsd = c.lenientOptional(Double.self, .costUsd) ?? 0
    }

    private enum CodingKeys: String, CodingKey {
        case groups, runs, agents, needsInput, running, queued, failed, waitingPermission, costUsd
    }
}

struct OverviewTruncated: Decodable, Sendable, Equatable {
    var runs = 0
    var agents = 0
    var groups = 0

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        runs = c.lenientInt(.runs) ?? 0
        agents = c.lenientInt(.agents) ?? 0
        groups = c.lenientInt(.groups) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case runs, agents, groups }

    var hiddenCount: Int { runs + agents + groups }
    var isEmpty: Bool { hiddenCount == 0 }
}

struct OverviewNotice: Decodable, Identifiable, Sendable, Equatable {
    /// laneLs | board | …
    let kind: String
    let message: String

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = c.lenientOptional(String.self, .kind) ?? ""
        message = c.lenientOptional(String.self, .message) ?? ""
    }

    private enum CodingKeys: String, CodingKey { case kind, message }

    var id: String { "\(kind):\(message)" }
}

// MARK: - What the system already answers (§3.6)

struct OverviewBreaker: Decodable, Sendable, Equatable {
    /// closed | open | half_open
    let state: String
    let reason: String?
    let detail: String?
    let since: String?
    let until: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        state = c.lenientOptional(String.self, .state) ?? "closed"
        reason = c.lenientOptional(String.self, .reason)
        detail = c.lenientOptional(String.self, .detail)
        since = c.lenientOptional(String.self, .since)
        until = c.lenientOptional(String.self, .until)
    }

    private enum CodingKeys: String, CodingKey { case state, reason, detail, since, until }

    var isTripped: Bool { state != "closed" }
}

struct OverviewProvider: Decodable, Identifiable, Sendable, Equatable {
    let id: String
    let breaker: OverviewBreaker?
    let agents: Int
    let running: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? ""
        breaker = c.lenientOptional(OverviewBreaker.self, .breaker)
        agents = c.lenientInt(.agents) ?? 0
        running = c.lenientInt(.running) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case id, breaker, agents, running }
}

struct OverviewUsageRow: Decodable, Identifiable, Sendable, Equatable {
    let provider: String
    let agents: Int
    let running: Int
    let totalCostUsd: Double

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = c.lenientOptional(String.self, .provider) ?? ""
        agents = c.lenientInt(.agents) ?? 0
        running = c.lenientInt(.running) ?? 0
        totalCostUsd = c.lenientOptional(Double.self, .totalCostUsd) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case provider, agents, running, totalCostUsd }

    var id: String { provider }
}

struct OverviewUsage: Decodable, Sendable, Equatable {
    let since: String?
    let totalCostUsd: Double
    let byProvider: [OverviewUsageRow]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        since = c.lenientOptional(String.self, .since)
        totalCostUsd = c.lenientOptional(Double.self, .totalCostUsd) ?? 0
        byProvider = c.lenientList(OverviewUsageRow.self, .byProvider)
    }

    private enum CodingKeys: String, CodingKey { case since, totalCostUsd, byProvider }
}

struct OverviewSchedule: Decodable, Identifiable, Sendable, Equatable {
    let id: String
    let name: String?
    /// active | paused | completed
    let status: String
    let cadence: String?
    let nextRunAt: String?
    let lastRunAt: String?
    let lead: String?
    let createdBy: String?
    let agentId: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? ""
        name = c.lenientOptional(String.self, .name)
        status = c.lenientOptional(String.self, .status) ?? "active"
        cadence = c.lenientOptional(String.self, .cadence)
        nextRunAt = c.lenientOptional(String.self, .nextRunAt)
        lastRunAt = c.lenientOptional(String.self, .lastRunAt)
        lead = c.lenientOptional(String.self, .lead)
        createdBy = c.lenientOptional(String.self, .createdBy)
        agentId = c.lenientOptional(String.self, .agentId)
    }

    private enum CodingKeys: String, CodingKey {
        case id, name, status, cadence, nextRunAt, lastRunAt, lead, createdBy, agentId
    }

    /// The schedule's prompt never reaches this payload (§3.3), so the row is name and cadence only.
    var headline: String { name?.trimmedNonEmpty ?? id }
}

struct OverviewApproval: Decodable, Identifiable, Sendable, Equatable {
    let id: String
    let agentId: String?
    let runId: String?
    /// One word: the tool being asked for. The input stays server-side (§3.5).
    let tool: String?
    let kind: String?
    let createdAt: String?
    let expiresAt: String?
    let approvalId: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? ""
        agentId = c.lenientOptional(String.self, .agentId)
        runId = c.lenientOptional(String.self, .runId)
        tool = c.lenientOptional(String.self, .tool)
        kind = c.lenientOptional(String.self, .kind)
        createdAt = c.lenientOptional(String.self, .createdAt)
        expiresAt = c.lenientOptional(String.self, .expiresAt)
        approvalId = c.lenientOptional(String.self, .approvalId)
    }

    private enum CodingKeys: String, CodingKey {
        case id, agentId, runId, tool, kind, createdAt, expiresAt, approvalId
    }

    /// The card's line: "Bash · LA-R200", the agent it belongs to being where the tap goes.
    var headline: String { tool?.trimmedNonEmpty ?? kind ?? id }
}

// MARK: - The one clipped activity line (§3.3)

struct OverviewActivityLine: Decodable, Sendable, Equatable {
    let at: String?
    let kind: String?
    let text: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        at = c.lenientOptional(String.self, .at)
        kind = c.lenientOptional(String.self, .kind)
        text = c.lenientOptional(String.self, .text)
    }

    private enum CodingKeys: String, CodingKey { case at, kind, text }
}

// MARK: - Runs

struct OverviewRun: Decodable, Identifiable, Sendable {
    let id: String
    let runId: String?
    let change: String?
    let lead: String?
    let title: String?
    /// The raw `WorkState`. The screen colours by `activity`, so these fourteen never reach the view.
    let state: String?
    let laneState: String?
    let activity: AgentActivity?
    let lane: String?
    let model: String?
    let chain: String?
    let workspace: String?
    let host: String?
    let queuePosition: Int?
    let priority: String?
    let cost: String?
    let direct: Bool
    let note: String?
    let createdAt: String?
    let endedAt: String?
    let attempts: Int
    let dirtyFiles: Int
    let empty: Bool
    let lastActivity: OverviewActivityLine?
    let agentIds: [String]
    let result: String?
    let verifyExit: Int?
    let laneLost: Bool
    let runnerLost: Bool
    let waitingPermission: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        runId = c.lenientOptional(String.self, .runId)
        change = c.lenientOptional(String.self, .change)
        lead = c.lenientOptional(String.self, .lead)
        title = c.lenientOptional(String.self, .title)
        state = c.lenientOptional(String.self, .state)
        laneState = c.lenientOptional(String.self, .laneState)
        activity = AgentActivity(rawValue: c.lenientOptional(String.self, .activity) ?? "")
        lane = c.lenientOptional(String.self, .lane)
        model = c.lenientOptional(String.self, .model)
        chain = c.lenientOptional(String.self, .chain)
        workspace = c.lenientOptional(String.self, .workspace)
        host = c.lenientOptional(String.self, .host)
        queuePosition = c.lenientInt(.queuePosition)
        priority = c.lenientOptional(String.self, .priority)
        cost = c.lenientOptional(String.self, .cost)
        direct = c.lenientOptional(Bool.self, .direct) ?? false
        note = c.lenientOptional(String.self, .note)
        createdAt = c.lenientOptional(String.self, .createdAt)
        endedAt = c.lenientOptional(String.self, .endedAt)
        attempts = c.lenientInt(.attempts) ?? 0
        dirtyFiles = c.lenientInt(.dirtyFiles) ?? 0
        empty = c.lenientOptional(Bool.self, .empty) ?? false
        lastActivity = c.lenientOptional(OverviewActivityLine.self, .lastActivity)
        agentIds = c.lenientList(String.self, .agentIds)
        result = c.lenientOptional(String.self, .result)
        verifyExit = c.lenientInt(.verifyExit)
        laneLost = c.lenientOptional(Bool.self, .laneLost) ?? false
        runnerLost = c.lenientOptional(Bool.self, .runnerLost) ?? false
        waitingPermission = c.lenientInt(.waitingPermission) ?? 0
    }

    private enum CodingKeys: String, CodingKey {
        case id, runId, change, lead, title, state, laneState, activity, lane, model, chain, workspace, host
        case queuePosition, priority, cost, direct, note, createdAt, endedAt, attempts, dirtyFiles, empty
        case lastActivity, agentIds, result, verifyExit, laneLost, runnerLost, waitingPermission
    }

    /// The agent this row may open (§4.6): a run with none is not a link.
    var agentId: String? { agentIds.first }

    var rowState: AgentRowState {
        AgentRowState(activity: activity, laneState: laneState, state: state, waitingPermission: waitingPermission)
    }

    /// Line 1: the run id, else the change, else the title, else the job id.
    var headline: String {
        for candidate in [runId, change, title] {
            if let text = candidate?.trimmedNonEmpty { return text }
        }
        return id
    }

    var chip: String? { lane?.trimmedNonEmpty }

    /// Line 2: the state word, the change, the host or "host unknown", the workspace (§4.2).
    /// Host and workspace are the two fields that are often absent (§2.2): never a wrong machine.
    var detailParts: [String] {
        var parts: [String] = []
        if let word = stateWord { parts.append(word) }
        if let change = change?.trimmedNonEmpty, change != headline { parts.append(change) }
        parts.append(hostWord)
        if let workspace = workspace?.trimmedNonEmpty { parts.append(workspace) }
        return parts
    }

    /// An unrecorded host says so (§2.2); it is never guessed from what the daemon has.
    var hostWord: String { host?.trimmedNonEmpty ?? String(localized: "host unknown") }

    /// The work is over, so nothing the owner answers now changes it: a `waitingPermission` left
    /// counting against a finished run is a leftover, not a question (§4.1 (2)).
    var activityFinished: Bool {
        switch activity {
        case .succeeded, .ended, .failed, .lost, .stopped: return true
        case .queued, .running, nil: return false
        }
    }

    /// A queued run shows where it waits; an unknown activity shows nothing rather than a wrong word.
    var stateWord: String? {
        guard rowState != .unknown else { return nil }
        if rowState == .queued, let queuePosition { return "\(rowState.label) · \(queuePosition)" }
        return rowState.label
    }

    /// Line 3: the lane's own sentence, else the agent's last activity. Never a body.
    var activityLine: String? { (note ?? lastActivity?.text)?.trimmedNonEmpty.map(OverviewClip.clip) }

    var timestamp: String? { endedAt ?? lastActivity?.at ?? createdAt }
}

// MARK: - Agents

struct OverviewSubagents: Decodable, Sendable, Equatable {
    var total = 0
    var running = 0

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        total = c.lenientInt(.total) ?? 0
        running = c.lenientInt(.running) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case total, running }
}

struct OverviewAgent: Decodable, Identifiable, Sendable {
    let id: String
    let shortId: String
    let title: String?
    let provider: String
    let model: String?
    let status: AgentStatus
    let bucket: AgentBucket
    let attentionReason: String?
    let pendingPermissions: Int
    let host: String?
    let external: Bool
    let runId: String?
    let lead: String?
    let parentAgentId: String?
    let startedOnDevice: String?
    let createdBy: String?
    let subagents: OverviewSubagents?
    let openTerminals: Int
    /// Only an external agent has one: a depth of the mac-side command queue.
    let pendingCommands: Int?
    let cwdBase: String?
    let updatedAt: String
    let lastActivity: OverviewActivityLine?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        shortId = c.lenientOptional(String.self, .shortId) ?? String(id.prefix(7))
        title = c.lenientOptional(String.self, .title)
        provider = c.lenientOptional(String.self, .provider) ?? ""
        model = c.lenientOptional(String.self, .model)
        status = AgentStatus(raw: c.lenientOptional(String.self, .status))
        bucket = AgentBucket(raw: c.lenientOptional(String.self, .bucket))
        attentionReason = c.lenientOptional(String.self, .attentionReason)
        pendingPermissions = c.lenientInt(.pendingPermissions) ?? 0
        host = c.lenientOptional(String.self, .host)
        external = c.lenientOptional(Bool.self, .external) ?? false
        runId = c.lenientOptional(String.self, .runId)
        lead = c.lenientOptional(String.self, .lead)
        parentAgentId = c.lenientOptional(String.self, .parentAgentId)
        startedOnDevice = c.lenientOptional(String.self, .startedOnDevice)
        createdBy = c.lenientOptional(String.self, .createdBy)
        subagents = c.lenientOptional(OverviewSubagents.self, .subagents)
        openTerminals = c.lenientInt(.openTerminals) ?? 0
        pendingCommands = c.lenientInt(.pendingCommands)
        cwdBase = c.lenientOptional(String.self, .cwdBase)
        updatedAt = c.lenientOptional(String.self, .updatedAt) ?? ""
        lastActivity = c.lenientOptional(OverviewActivityLine.self, .lastActivity)
    }

    private enum CodingKeys: String, CodingKey {
        case id, shortId, title, provider, model, status, bucket, attentionReason, pendingPermissions, host
        case external, runId, lead, parentAgentId, startedOnDevice, createdBy, subagents, openTerminals
        case pendingCommands, cwdBase, updatedAt, lastActivity
    }

    var rowState: AgentRowState { AgentRowState(bucket: bucket, status: status) }

    /// Line 1: the title, else the folder it works in, else the short id.
    var headline: String { title?.trimmedNonEmpty ?? cwdBase?.trimmedNonEmpty ?? shortId }

    /// The chip: "claude · opus-4-5", as today's row writes it.
    var chip: String? {
        let line = [provider, model].compactMap { $0?.trimmedNonEmpty }.joined(separator: " · ")
        return line.isEmpty ? nil : line
    }

    var detailParts: [String] {
        var parts = [rowState.label]
        if let runId { parts.append(runId) }
        parts.append(hostWord)
        if let cwdBase = cwdBase?.trimmedNonEmpty { parts.append(cwdBase) }
        return parts
    }

    var hostWord: String { host?.trimmedNonEmpty ?? String(localized: "host unknown") }

    var activityLine: String? { lastActivity?.text?.trimmedNonEmpty.map(OverviewClip.clip) }
}

// MARK: - Groups and their orchestrator

/// How the daemon knows who runs this lead's work (§7.4). `leadOnly` is the honest nothing.
enum OrchestratorEvidence: String, Sendable {
    case session, parentLabel, idAgent, taskOwner, createdBy, leadOnly
}

struct OverviewOrchestrator: Decodable, Sendable {
    /// session | agent | lead | none
    let kind: String?
    let agentId: String?
    let sessionId: String?
    let title: String?
    let provider: String?
    let model: String?
    let host: String?
    let status: String?
    let updatedAt: String?
    let evidence: OrchestratorEvidence

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = c.lenientOptional(String.self, .kind)
        agentId = c.lenientOptional(String.self, .agentId)
        sessionId = c.lenientOptional(String.self, .sessionId)
        title = c.lenientOptional(String.self, .title)
        provider = c.lenientOptional(String.self, .provider)
        model = c.lenientOptional(String.self, .model)
        host = c.lenientOptional(String.self, .host)
        status = c.lenientOptional(String.self, .status)
        updatedAt = c.lenientOptional(String.self, .updatedAt)
        evidence = OrchestratorEvidence(rawValue: c.lenientOptional(String.self, .evidence) ?? "") ?? .leadOnly
    }

    private enum CodingKeys: String, CodingKey {
        case kind, agentId, sessionId, title, provider, model, host, status, updatedAt, evidence
    }

    /// The coding agent as agentd names it (§2.2: a lane name and a provider id are not one vocabulary).
    var noun: String? {
        guard let provider = provider?.trimmedNonEmpty else { return nil }
        return provider == "claude-session" ? "Claude session" : provider
    }

    private var named: String { title?.trimmedNonEmpty ?? noun ?? "" }

    /// The caption under the group header (§4.1 (3)); the evidence decides the wording, never a guess.
    func caption(now: Date = Date()) -> String {
        let unnamed = String(localized: "no orchestrator recorded")
        guard evidence != .leadOnly else { return unnamed }
        let name = named.isEmpty ? (sessionId?.trimmedNonEmpty ?? agentId ?? "") : named
        let who: String
        switch evidence {
        case .session:
            who = [noun, name.isEmpty ? nil : "“\(name)”"].compactMap { $0 }.joined(separator: " ")
        case .idAgent: who = "\(String(localized: "declared by")) \(name)"
        case .parentLabel: who = "\(String(localized: "subagent of")) \(name)"
        case .taskOwner, .createdBy: who = "\(String(localized: "started by")) \(name)"
        case .leadOnly: who = ""
        }
        guard !who.isEmpty else { return unnamed }
        let facts = [model?.trimmedNonEmpty, host?.trimmedNonEmpty, AgentDates.relative(updatedAt, now: now)]
            .compactMap { $0 }
        return (["\(String(localized: "orchestrated by")) \(who)"] + facts).joined(separator: " · ")
    }
}

/// The board row, as S5 will send it (§3.4). Absent until then: `nil`, not empty.
struct OverviewWorkspace: Decodable, Identifiable, Sendable {
    let name: String?
    let branch: String?
    let state: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = c.lenientOptional(String.self, .name)
        branch = c.lenientOptional(String.self, .branch)
        state = c.lenientOptional(String.self, .state)
    }

    private enum CodingKeys: String, CodingKey { case name, branch, state }

    var id: String { name ?? branch ?? "" }
}

struct OverviewGroup: Decodable, Identifiable, Sendable {
    /// lead:<CODE> | direct:<owner> | session:<host>:<id>
    let key: String
    let lead: String?
    /// lead | direct | session
    let kind: String?
    /// `nil` when nothing says who runs this (§3.2).
    let orchestrator: OverviewOrchestrator?
    let runs: [OverviewRun]
    let agents: [OverviewAgent]
    let workspaces: [OverviewWorkspace]?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = c.lenientOptional(String.self, .key) ?? ""
        lead = c.lenientOptional(String.self, .lead)
        kind = c.lenientOptional(String.self, .kind)
        orchestrator = c.lenientOptional(OverviewOrchestrator.self, .orchestrator)
        runs = c.lenientList(OverviewRun.self, .runs)
        agents = c.lenientList(OverviewAgent.self, .agents)
        workspaces = c.lenientOptionalList(OverviewWorkspace.self, .workspaces)
    }

    private enum CodingKeys: String, CodingKey {
        case key, lead, kind, orchestrator, runs, agents, workspaces
    }

    /// Stable across refreshes: a group that arrives without a key is still the same group.
    var id: String { key.isEmpty ? "\(kind ?? ""):\(lead ?? "")" : key }

    var hasUnfinished: Bool {
        runs.contains { $0.rowState.isUnfinished } || agents.contains { $0.rowState.isUnfinished }
    }
}

struct OverviewLoose: Decodable, Sendable {
    let runs: [OverviewRun]
    let agents: [OverviewAgent]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        runs = c.lenientList(OverviewRun.self, .runs)
        agents = c.lenientList(OverviewAgent.self, .agents)
    }

    private enum CodingKeys: String, CodingKey { case runs, agents }

    init(runs: [OverviewRun], agents: [OverviewAgent]) {
        self.runs = runs
        self.agents = agents
    }

    static let empty = OverviewLoose(runs: [], agents: [])
    var isEmpty: Bool { runs.isEmpty && agents.isEmpty }
}

// MARK: - Failures within the horizon

struct OverviewFailure: Decodable, Identifiable, Sendable {
    /// run | agent
    let kind: String
    let what: String?
    let id: String
    let title: String?
    let lane: String?
    let provider: String?
    let model: String?
    let host: String?
    let when: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = c.lenientOptional(String.self, .kind) ?? "run"
        what = c.lenientOptional(String.self, .what)
        id = c.lenientOptional(String.self, .id) ?? ""
        title = c.lenientOptional(String.self, .title)
        lane = c.lenientOptional(String.self, .lane)
        provider = c.lenientOptional(String.self, .provider)
        model = c.lenientOptional(String.self, .model)
        host = c.lenientOptional(String.self, .host)
        when = c.lenientOptional(String.self, .when)
    }

    private enum CodingKeys: String, CodingKey {
        case kind, what, id, title, lane, provider, model, host, when
    }

    var headline: String { title?.trimmedNonEmpty ?? id }

    /// A failure of kind `agent` is an agent row and opens the detail; a run has no agent to open
    /// until S11's `RunDetailView` exists (§4.6).
    var agentRef: String? { kind == "agent" ? id.trimmedNonEmpty : nil }

    var chip: String? {
        let line = [lane ?? provider, model].compactMap { $0?.trimmedNonEmpty }.joined(separator: " · ")
        return line.isEmpty ? nil : line
    }
}

// MARK: - The payload

struct AgentsOverviewResponse: Decodable, Sendable {
    let generatedAt: String?
    let horizonHours: Int
    let counts: OverviewCounts
    /// Only the hosts the daemon actually has recorded (§2.2).
    let hosts: [String]
    let providers: [OverviewProvider]
    let usage: OverviewUsage?
    let schedules: [OverviewSchedule]
    let approvals: [OverviewApproval]
    let groups: [OverviewGroup]
    let loose: OverviewLoose
    let failedRecently: [OverviewFailure]
    let notices: [OverviewNotice]
    let truncated: OverviewTruncated

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = c.lenientOptional(String.self, .generatedAt)
        horizonHours = c.lenientInt(.horizonHours) ?? 72
        counts = c.lenientOptional(OverviewCounts.self, .counts) ?? OverviewCounts()
        hosts = c.lenientList(String.self, .hosts)
        providers = c.lenientList(OverviewProvider.self, .providers)
        usage = c.lenientOptional(OverviewUsage.self, .usage)
        schedules = c.lenientList(OverviewSchedule.self, .schedules)
        approvals = c.lenientList(OverviewApproval.self, .approvals)
        groups = c.lenientList(OverviewGroup.self, .groups)
        loose = c.lenientOptional(OverviewLoose.self, .loose) ?? .empty
        failedRecently = c.lenientList(OverviewFailure.self, .failedRecently)
        notices = c.lenientList(OverviewNotice.self, .notices)
        truncated = c.lenientOptional(OverviewTruncated.self, .truncated) ?? OverviewTruncated()
    }

    private enum CodingKeys: String, CodingKey {
        case generatedAt, horizonHours, counts, hosts, providers, usage, schedules, approvals
        case groups, loose, failedRecently, notices, truncated
    }

    var allAgents: [OverviewAgent] { groups.flatMap(\.agents) + loose.agents }
    var allRuns: [OverviewRun] { groups.flatMap(\.runs) + loose.runs }
    /// Every agent the screen shows, for the stream's "is this one of mine" test (§4.5).
    var agentIds: Set<String> { Set(allAgents.map(\.id)) }
    var isEmpty: Bool { groups.isEmpty && loose.isEmpty && failedRecently.isEmpty }
}

// MARK: - The status-strip filter (§4.1 (1))

enum OverviewFilter: String, CaseIterable, Sendable, Equatable {
    case needsInput, running, queued, failed

    var label: String {
        switch self {
        case .needsInput: return String(localized: "Needs you")
        case .running: return String(localized: "Running")
        case .queued: return String(localized: "Queued")
        case .failed: return String(localized: "Failed")
        }
    }

    func count(in counts: OverviewCounts) -> Int {
        switch self {
        case .needsInput: return counts.needsInput + counts.waitingPermission
        case .running: return counts.running
        case .queued: return counts.queued
        case .failed: return counts.failed
        }
    }

    func matches(_ state: AgentRowState) -> Bool {
        switch self {
        case .needsInput: return state == .needsInput
        case .running: return state == .running || state == .verifying || state == .merging
        case .queued: return state == .queued
        case .failed: return state == .failed || state == .lost
        }
    }
}

// MARK: - Shared bits

enum OverviewClip {
    /// The server clips a note at 200 and an activity line at 120; a phone row has room for less,
    /// so line 3 is clipped here too rather than truncated by the layout.
    static let limit = 120

    static func clip(_ text: String) -> String {
        text.count > limit ? String(text.prefix(limit)) + "…" : text
    }
}

extension String {
    /// Whitespace-only is absent: an empty title must fall through to the next name, not render blank.
    var trimmedNonEmpty: String? {
        let trimmed = trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

extension KeyedDecodingContainer {
    /// A list whose broken elements are dropped, `nil` when the key is missing, null or mistyped —
    /// which keeps "the daemon does not send this" distinguishable from "there are none" (§3.4).
    func lenientOptionalList<T: Decodable>(_ type: T.Type, _ key: Key) -> [T]? {
        guard let list = (try? decodeIfPresent(LenientList<T>.self, forKey: key)) ?? nil else { return nil }
        return list.items
    }

    /// An integer that may arrive as `142` or as `142.0`.
    func lenientInt(_ key: Key) -> Int? {
        if let value = lenientOptional(Int.self, key) { return value }
        return lenientOptional(Double.self, key).flatMap { Int(exactly: $0) }
    }
}
