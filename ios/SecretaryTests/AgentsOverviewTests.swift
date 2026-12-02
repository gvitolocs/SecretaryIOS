import XCTest
@testable import Secretary

/// The Agents screen (docs/design/agents-app-overview.md §3.2, §4, S3): the payload decodes leniently,
/// the store answers the sections and the refresh policy, and a server without the route falls back.

@MainActor
final class AgentsOverviewTests: XCTestCase {
    override func setUp() {
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
    }

    // MARK: - Fixtures

    /// A payload shaped like §3.2: two groups, one loose agent, failures, notices and a truncation.
    nonisolated static let overviewJSON = """
    {
      "generatedAt": "2026-12-02T12:34:56Z",
      "horizonHours": 72,
      "counts": {"groups":2,"runs":4,"agents":3,"needsInput":1,"running":2,"queued":1,"failed":2,"waitingPermission":1,"costUsd":12.4},
      "hosts": ["nezopt"],
      "providers": [{"id":"claude","breaker":{"state":"open","reason":"3 failures"},"agents":2,"running":1}],
      "usage": {"since":"2026-11-30T12:34:56Z","totalCostUsd":12.4,"byProvider":[{"provider":"claude","agents":2,"running":1,"totalCostUsd":9.1}]},
      "schedules": [{"id":"sch-1","name":"nightly","status":"active","cadence":"03:10","nextRunAt":"2026-12-03T03:10:00Z","lead":"LA"}],
      "approvals": [{"id":"perm-1","agentId":"agt_b","runId":"LA-R201","tool":"Bash","kind":"agent.permission"}],
      "groups": [
        {"key":"lead:LA","lead":"LA","kind":"lead",
         "orchestrator":{"kind":"session","agentId":"01hz","sessionId":"nezopt:9f2c1a","title":"LA nightly 2",
                         "provider":"claude-session","model":"opus-4-5","host":"nezopt","status":"running",
                         "updatedAt":"2026-12-02T12:30:04Z","evidence":"session"},
         "runs":[
           {"id":"wk-1","runId":"LA-R200","change":"LA-C090","lead":"LA","title":"Agents screen note",
            "state":"running","laneState":"running","activity":"running","lane":"qoder","model":"glm-4-7",
            "workspace":"SecretaryIOS","host":null,"queuePosition":null,"priority":"high","direct":false,
            "note":"3 files open","createdAt":"2026-12-02T11:30:00Z","endedAt":null,"attempts":2,
            "agentIds":["agt_a"],"waitingPermission":0},
           {"id":"wk-2","runId":"LA-R201","title":"search index","activity":"queued","lane":"qoder",
            "queuePosition":2,"direct":false,"createdAt":"2026-12-02T11:00:00Z","agentIds":[],
            "note":"A lane note that goes on and on and is meant to be longer than the room a phone row has, so the clip in the model is what the row shows instead of a truncation by the layout: everything past the limit is dropped and an ellipsis takes its place, here in the fixture."}
         ],
         "agents":[
           {"id":"agt_a","shortId":"agt_a","title":"LA-C090 note","provider":"claude","model":"opus-4-5",
            "status":"running","bucket":"running","pendingPermissions":0,"host":null,"external":false,
            "lead":"LA","createdBy":"mcp:lead","subagents":{"total":3,"running":1},"openTerminals":1,
            "cwdBase":"la-r200-agents-screen-design","updatedAt":"2026-12-02T12:34:00Z",
            "lastActivity":{"at":"2026-12-02T12:33:50Z","kind":"tool_call","text":"Read crates/lucina-agents/work.rs"}},
           {"id":"agt_b","shortId":"agt_b","title":"index rebuild","provider":"qoder","model":"glm-4-7",
            "status":"waiting","bucket":"needs_input","attentionReason":"permission","pendingPermissions":1,
            "host":"nezopt","external":true,"runId":"LA-R201","lead":"LA","openTerminals":0,
            "pendingCommands":3,"cwdBase":"search-index","updatedAt":"2026-12-02T12:33:00Z"}
         ]},
        {"key":"direct:nezopt","lead":null,"kind":"direct","orchestrator":null,
         "runs":[{"id":"wk-3","runId":"deep-task-7","activity":"lost","provider":"codex","lane":"direct",
                  "direct":true,"createdAt":"2026-12-01T09:00:00Z","agentIds":["agt_c"]}],
         "agents":[]}
      ],
      "loose":{"runs":[],"agents":[{"id":"agt_d","shortId":"agt_d","provider":"codex","model":"gpt-5",
        "status":"idle","bucket":"done","updatedAt":"2026-12-02T11:55:00Z"}]},
      "failedRecently":[
        {"kind":"run","what":"crashed","id":"wk-9","title":"reindex","provider":"claude","model":"opus-4-5","when":"2026-12-02T08:00:00Z"},
        {"kind":"agent","what":"failed","id":"agt_e","title":"sync notes","provider":"secretary-code","host":"mac","when":"2026-12-01T08:00:00Z"}
      ],
      "notices":[{"kind":"laneLs","message":"lane ls did not answer: queue positions may be stale"}],
      "truncated":{"runs":214,"agents":0,"groups":0}
    }
    """

    /// The same group with what §2.2 says is often missing: no host, no orchestrator, no workspace.
    nonisolated static let sparseJSON = """
    {"horizonHours":72,"counts":{"groups":1,"runs":1,"agents":1},
     "groups":[{"key":"lead:LA","lead":"LA","kind":"lead",
       "runs":[{"id":"wk-1","runId":"LA-R200","state":"running","direct":false,"agentIds":["agt_a"]}],
       "agents":[{"id":"agt_a","provider":"claude","status":"idle","bucket":"nonsense","updatedAt":"x"}]}],
     "loose":{"runs":[],"agents":[]},"notices":[],"failedRecently":[]}
    """

    /// §4.1 (2) and §4.6 in one small payload: a finished run with a permission left counting against
    /// it, a live run with a real question, and a queued row with no timestamps at all, so its
    /// VoiceOver sentence can be asserted whole instead of against whatever the clock says.
    nonisolated static let liftJSON = """
    {"horizonHours":72,"counts":{"groups":1,"runs":3,"agents":0},
     "groups":[{"key":"lead:LA","lead":"LA","kind":"lead","orchestrator":null,"runs":[
       {"id":"wk-1","runId":"LA-R200","activity":"succeeded","waitingPermission":2,"lane":"qoder","host":"nezopt","direct":false,"agentIds":["agt_a"]},
       {"id":"wk-2","runId":"LA-R201","activity":"running","waitingPermission":1,"lane":"codex","host":"nezopt","direct":false,"agentIds":["agt_b"]},
       {"id":"wk-3","runId":"LA-R202","activity":"queued","queuePosition":2,"lane":"qoder","host":"nezopt","direct":false,"agentIds":[]}
     ],"agents":[]}],
     "loose":{"runs":[],"agents":[]},"notices":[],"failedRecently":[]}
    """

    nonisolated static let notFoundJSON = """
    {"error":{"code":"not_found","message":"no route /agents/overview"}}
    """

    nonisolated static let errorJSON = """
    {"error":{"code":"unauthorized","message":"missing access key"}}
    """

    /// The store the screen has: the view says it is up before it asks for anything, so these do too.
    private func store(_ replies: @escaping (URLRequest) -> StubURLProtocol.Reply,
                       debounce: Duration = .milliseconds(40),
                       floorSeconds: TimeInterval = 0) -> AgentsOverviewStore {
        StubURLProtocol.handler = replies
        let client = StubURLProtocol.makeClient()
        let s = AgentsOverviewStore(api: { AgentsAPI(client: client) }, debounce: debounce, floorSeconds: floorSeconds)
        s.setActive(true)
        return s
    }

    private func overviewStore(_ body: String = AgentsOverviewTests.overviewJSON) -> AgentsOverviewStore {
        store { _ in StubURLProtocol.Reply(body: body) }
    }

    private func loaded(_ body: String = AgentsOverviewTests.overviewJSON) async throws -> AgentsOverviewStore {
        let s = overviewStore(body)
        await s.refresh()
        _ = try XCTUnwrap(s.payload)
        return s
    }

    private func paths() -> [String] { StubURLProtocol.requests.compactMap { $0.url?.path } }

    // MARK: - Decoding (§3.2)

    func testThePayloadDecodesIntoGroupsAndRows() throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.overviewJSON)
        XCTAssertEqual(p.horizonHours, 72)
        XCTAssertEqual(p.groups.map(\.key), ["lead:LA", "direct:nezopt"], "the daemon's order is kept")
        XCTAssertEqual(p.groups[0].runs.map(\.headline), ["LA-R200", "LA-R201"])
        XCTAssertEqual(p.groups[0].agents.map(\.headline), ["LA-C090 note", "index rebuild"])
        XCTAssertEqual(p.loose.agents.map(\.id), ["agt_d"])
        XCTAssertEqual(p.groups[0].runs[0].rowState, .running)
        XCTAssertEqual(p.groups[0].runs[0].chip, "qoder", "the lane is the chip")
        XCTAssertEqual(p.groups[0].agents[1].rowState, .needsInput)
        XCTAssertEqual(p.groups[0].agents[1].chip, "qoder · glm-4-7", "an agent's chip is provider · model")
        XCTAssertEqual(p.groups[1].runs[0].rowState, .lost)
        XCTAssertEqual(p.loose.agents[0].rowState, .ended)
    }

    func testActivityIsTheStateTheRowColoursBy() throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.overviewJSON)
        XCTAssertEqual(p.groups[0].runs[1].rowState, .queued)
        XCTAssertEqual(p.groups[0].runs[1].stateWord, "Queued · 2", "a queued run says where it waits")
        // A pending ask wins over the activity; a leadOnly group says nothing rather than guessing.
        XCTAssertEqual(p.groups[0].runs[0].waitingPermission, 0)
        XCTAssertEqual(AgentRowState(activity: .running, laneState: "verifying", state: nil, waitingPermission: 0), .verifying)
        XCTAssertEqual(AgentRowState(activity: .running, laneState: nil, state: "merging", waitingPermission: 0), .merging)
        XCTAssertEqual(AgentRowState(activity: nil, laneState: nil, state: nil, waitingPermission: 1), .needsInput)
        XCTAssertEqual(AgentRowState(activity: nil, laneState: nil, state: nil, waitingPermission: 0), .unknown)
    }

    func testTheNoteIsClippedByTheModelAndNotByTheLayout() throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.overviewJSON)
        XCTAssertEqual(p.groups[0].runs[0].activityLine, "3 files open")
        let long = try XCTUnwrap(p.groups[0].runs[1].activityLine)
        XCTAssertEqual(long.count, OverviewClip.limit + 1, "clipped to the limit plus the ellipsis")
        XCTAssertTrue(long.hasSuffix("…"))
        XCTAssertEqual(p.groups[0].agents[0].activityLine, "Read crates/lucina-agents/work.rs")
        XCTAssertNil(p.groups[0].agents[1].activityLine, "no note: line 3 is omitted")
    }

    func testAMissingOrchestratorIsNotAGuess() throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.overviewJSON)
        XCTAssertNotNil(p.groups[0].orchestrator)
        let now = try XCTUnwrap(AgentDates.parse("2026-12-02T12:30:04Z"))
        XCTAssertEqual(p.groups[0].orchestrator?.caption(now: now),
                       "orchestrated by Claude session “LA nightly 2” · opus-4-5 · nezopt · now")
        XCTAssertNil(p.groups[1].orchestrator, "a direct group records nothing")
        let leadOnly = try Fixtures.decode(OverviewOrchestrator.self, #"{"kind":"lead","evidence":"leadOnly"}"#)
        XCTAssertEqual(leadOnly.caption(), "no orchestrator recorded")
        let byLabel = try Fixtures.decode(OverviewOrchestrator.self, #"{"kind":"agent","title":"LA nightly","evidence":"parentLabel"}"#)
        XCTAssertEqual(byLabel.caption(), "orchestrated by subagent of LA nightly")
    }

    // MARK: - What is missing (§2.2, §4.4)

    func testMissingKeysDecodeWithoutCrashingAndSayHostUnknown() async throws {
        let s = try await loaded(Self.sparseJSON)
        let group = try XCTUnwrap(s.payload?.groups.first)
        XCTAssertNil(group.orchestrator)
        let run = try XCTUnwrap(group.runs.first)
        XCTAssertNil(run.host)
        XCTAssertNil(run.workspace)
        XCTAssertNil(run.activity)
        XCTAssertEqual(run.rowState, .unknown, "no activity: no invented word")
        XCTAssertNil(run.stateWord)
        XCTAssertEqual(run.detailParts, ["host unknown"], "the row renders — rather than a wrong machine")
        XCTAssertEqual(run.headline, "LA-R200")
        XCTAssertEqual(run.chip, nil)
        XCTAssertEqual(s.visibleGroups.count, 1)
        XCTAssertEqual(s.visibleGroups.first?.caption, "no orchestrator recorded")
        XCTAssertFalse(s.unavailable)
    }

    func testTruncationAndNoticesReachTheFootnotes() async throws {
        let s = try await loaded()
        XCTAssertEqual(s.truncated.runs, 214)
        XCTAssertFalse(s.truncated.isEmpty)
        XCTAssertEqual(s.notices.map(\.kind), ["laneLs"])
        XCTAssertEqual(s.failedRecently.count, 2)
        XCTAssertEqual(s.failedRecently[0].agentRef, nil, "a failed run has no agent to open")
        XCTAssertEqual(s.failedRecently[1].agentRef, "agt_e", "a failed agent is a row")
    }

    func testUnknownFieldsAndBadTypesAreDroppedPerElement() throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, """
        {"counts":{"groups":"two","runs":null,"failed":3},"hosts":["nezopt",5,null],
         "providers":[{"id":"claude","breaker":"open"},{"id":"codex","breaker":{"state":"half_open"}}],
         "groups":[{"key":"lead:LA","runs":[{"noId":true},{"id":"wk-2","runId":"LA-R2","activity":"teleporting"}],
                    "agents":[{"noId":true},{"id":"agt_a","provider":"claude"}]}],
         "loose":null,"notices":[{"kind":"board"},{"message":"no kind"}],"truncated":{"runs":"many"}}
        """)
        XCTAssertEqual(p.counts.groups, 0, "a count that is not a number is no count")
        XCTAssertEqual(p.counts.failed, 3)
        XCTAssertEqual(p.hosts, ["nezopt"])
        XCTAssertEqual(p.providers.map(\.id), ["claude", "codex"])
        XCTAssertNil(p.providers.first?.breaker, "a breaker that is not an object is no breaker")
        XCTAssertEqual(p.providers.last?.breaker?.isTripped, true)
        XCTAssertEqual(p.groups.first?.runs.map(\.id), ["wk-2"], "a bad row drops itself, not the group")
        XCTAssertEqual(p.groups.first?.agents.map(\.id), ["agt_a"])
        XCTAssertEqual(p.groups.first?.runs.first?.rowState, .unknown)
        XCTAssertTrue(p.loose.isEmpty)
        XCTAssertEqual(p.notices.count, 2)
        XCTAssertEqual(p.truncated.runs, 0)
        XCTAssertTrue(p.truncated.isEmpty)
    }

    // MARK: - Sections and the filter (§4.1)

    func testNeedsYouLiftsARowOutOfItsGroup() async throws {
        let s = try await loaded()
        XCTAssertEqual(s.needsYou.map(\.headline), ["index rebuild"])
        XCTAssertTrue(s.visibleGroups.contains { section in section.agents.contains { $0.id == "agt_b" } },
                      "the row stays in its group too")
        s.filter = .running
        XCTAssertTrue(s.needsYou.isEmpty, "a filtered screen shows the filter, not the lift")
    }

    func testAQuestionOnARunThatAlreadyFinishedIsNotLifted() async throws {
        let s = try await loaded(Self.liftJSON)
        let runs = try XCTUnwrap(s.payload?.groups.first?.runs)
        XCTAssertEqual(runs.map(\.rowState), [.needsInput, .needsInput, .queued], "the ask is still what colours the row")
        XCTAssertEqual(s.needsYou.map(\.headline), ["LA-R201"], "only a run that can still answer is lifted")
        XCTAssertFalse(AgentsRow.run(runs[0]).waitsForOwner, "a succeeded run with a leftover permission is not a question")
        XCTAssertTrue(AgentsRow.run(runs[1]).waitsForOwner)
    }

    func testTheVoiceOverSentenceSaysTheStateOnce() async throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.liftJSON)
        let queued = try XCTUnwrap(p.groups.first?.runs.first(where: { $0.id == "wk-3" }))
        let row = AgentsRow.run(queued)
        XCTAssertEqual(row.detailParts, ["Queued · 2", "nezopt"], "the queue position rides inside the state word")
        XCTAssertEqual(row.accessibilityLabel, "LA-R202, Queued · 2, qoder, nezopt")
    }

    func testTheStatusStripCountsAndTheFilterNarrowsTheGroups() async throws {
        let s = try await loaded()
        XCTAssertEqual(s.counts.groups, 2)
        XCTAssertEqual(OverviewFilter.needsInput.count(in: s.counts), 2, "needsInput plus a waiting permission")
        XCTAssertEqual(OverviewFilter.running.count(in: s.counts), 2)
        XCTAssertEqual(OverviewFilter.queued.count(in: s.counts), 1)
        XCTAssertEqual(OverviewFilter.failed.count(in: s.counts), 2)
        XCTAssertEqual(s.visibleGroups.flatMap(\.rows).count, 5, "no filter: every row of both groups")
        s.toggle(.queued)
        XCTAssertEqual(s.filter, .queued)
        XCTAssertEqual(s.visibleGroups.flatMap(\.rows).map(\.headline), ["LA-R201"])
        XCTAssertEqual(s.visibleGroups.flatMap(\.rows).count, 1)
        XCTAssertNil(s.looseSection, "the loose agent is not queued")
        s.toggle(.queued)
        XCTAssertNil(s.filter, "a second tap clears it")
        XCTAssertEqual(s.visibleGroups.flatMap(\.rows).count, 5)
    }

    func testAnEmptyGroupIsNotShown() async throws {
        let s = try await loaded(Self.sparseJSON)
        XCTAssertNil(s.looseSection)
        XCTAssertEqual(s.visibleGroups.count, 1)
        XCTAssertTrue(s.hasAnything)
        XCTAssertFalse(s.showsNothing, "the group has rows")
    }

    // MARK: - The row (§4.2, §4.6)

    func testARowIsItsLinesAndItsAccessibilitySentence() async throws {
        let p = try Fixtures.decode(AgentsOverviewResponse.self, Self.overviewJSON)
        let row = AgentsRow.run(p.groups[0].runs[0])
        XCTAssertEqual(row.headline, "LA-R200")
        XCTAssertEqual(row.subtitleName, "Agents screen note")
        XCTAssertEqual(row.detailParts, ["Running", "LA-C090", "host unknown", "SecretaryIOS"])
        XCTAssertEqual(row.activityLine, "3 files open")
        XCTAssertEqual(row.agentId, "agt_a", "the tap goes to the agent it is tied to")
        XCTAssertTrue(row.isRun)
        let spoken = row.accessibilityLabel
        XCTAssertTrue(spoken.hasPrefix("LA-R200, Agents screen note, Running"), spoken)
        XCTAssertTrue(spoken.contains("qoder"), spoken)
        let agent = AgentsRow.agent(p.groups[0].agents[0])
        XCTAssertFalse(agent.isRun)
        XCTAssertNil(agent.subtitleName)
        XCTAssertTrue(agent.accessibilityLabel.contains("claude · opus-4-5"), agent.accessibilityLabel)
        XCTAssertEqual(AgentsRow.run(p.groups[1].runs[0]).rowState, .lost)
    }

    func testAListRowStillRendersInTheNewStyle() throws {
        let items = try Fixtures.decode(AgentListResponse.self, AgentsTests.itemsJSON).agents
        let rows = items.map(AgentsRow.legacy)
        XCTAssertEqual(rows.map(\.headline), ["Fix the login bug", "Pokoin", "agt_c"])
        XCTAssertEqual(rows[0].rowState, .running)
        XCTAssertEqual(rows[0].chip, "claude · opus-5-5")
        XCTAssertEqual(rows[1].rowState, .needsInput)
        XCTAssertEqual(rows[1].detailParts, ["Needs permission", "mac"], "an external item names its host")
        XCTAssertEqual(rows[0].agentId, "agt_0123456789abcdef")
    }

    // MARK: - Fetch and fallback (§4.4)

    func testARefreshFillsThePayloadAndClearsTheFallback() async throws {
        let s = overviewStore()
        await s.refresh()
        XCTAssertTrue(s.loaded)
        XCTAssertFalse(s.unavailable)
        XCTAssertNil(s.loadError)
        XCTAssertFalse(s.refreshing, "the flag does not outlive the fetch")
        XCTAssertTrue(s.fallbackItems.isEmpty)
        XCTAssertEqual(paths(), ["/v1/agents/overview"])
    }

    func testTheHorizonIsAskedForAndTheArchivedTailWidensIt() async throws {
        let s = overviewStore()
        await s.refresh()
        let query = try XCTUnwrap(StubURLProtocol.requests.first?.url?.query)
        XCTAssertTrue(query.contains("horizon=\(AgentsOverviewStore.horizonHours)"), query)
        await s.setArchived(true)
        XCTAssertTrue(s.showArchived)
        let wide = try XCTUnwrap(StubURLProtocol.requests.last?.url?.query)
        XCTAssertTrue(wide.contains("horizon=\(AgentsOverviewStore.archivedHorizonHours)"), wide)
    }

    func testFourOhFourKeepsTheListAndDrawsItInTheseRows() async throws {
        let s = store { request in
            request.url?.path == "/v1/agents/overview"
                ? StubURLProtocol.Reply(status: 404, body: Self.notFoundJSON)
                : StubURLProtocol.Reply(body: AgentsTests.itemsJSON)
        }
        await s.refresh()
        XCTAssertTrue(s.unavailable)
        XCTAssertNil(s.loadError, "an old daemon is not an error")
        XCTAssertNil(s.payload)
        XCTAssertEqual(s.fallbackItems.count, 3)
        XCTAssertEqual(s.legacyRows.map(\.headline), ["Fix the login bug", "Pokoin", "agt_c"])
        XCTAssertEqual(s.counts.agents, 3, "the strip counts the list too")
        XCTAssertEqual(s.counts.needsInput, 1)
        XCTAssertEqual(paths(), ["/v1/agents/overview", "/v1/agents/items"])
        XCTAssertNotNil(s.pluginLine, "the plugins card has a line")
    }

    func testABadOriginSaysSoAndKeepsWhatItHad() async throws {
        // The stub records the request before it answers, so the second one is the failing one.
        let s = store { request in
            request.url?.path == "/v1/agents/overview" && StubURLProtocol.requests.count <= 1
                ? StubURLProtocol.Reply(body: Self.overviewJSON)
                : StubURLProtocol.Reply(status: 401, body: Self.errorJSON)
        }
        await s.refresh()
        let payload = try XCTUnwrap(s.payload)
        await s.refresh()
        XCTAssertEqual(s.payload?.groups.map(\.key), payload.groups.map(\.key), "the screen keeps the last payload")
        XCTAssertFalse(s.unavailable)
        XCTAssertNotNil(s.loadError)
        XCTAssertFalse(s.refreshing)
    }

    func testThePluginsCardPrefersTheOverviewCounts() async throws {
        let s = overviewStore()
        XCTAssertNil(s.pluginLine, "never loaded: the card reads the list")
        await s.refresh()
        XCTAssertEqual(s.pluginLine, "2 need you", "needsInput and a waiting permission")
        let runningOnly = overviewStore("""
        {"horizonHours":72,"counts":{"needsInput":0,"running":3},"groups":[],"loose":{"runs":[],"agents":[]}}
        """)
        await runningOnly.refresh()
        XCTAssertEqual(runningOnly.pluginLine, "3 running")
    }

    func testAnEmptyServerIsAnEmptyScreen() async throws {
        let s = overviewStore("""
        {"horizonHours":72,"counts":{"groups":0,"runs":0,"agents":0},"groups":[],"loose":{"runs":[],"agents":[]},
         "notices":[],"failedRecently":[],"truncated":{"runs":0,"agents":0,"groups":0}}
        """)
        await s.refresh()
        XCTAssertTrue(s.hasAnything)
        XCTAssertTrue(s.showsNothing, "nothing at all: the empty state speaks")
        XCTAssertTrue(s.visibleGroups.isEmpty)
        XCTAssertNil(s.looseSection)
        XCTAssertTrue(s.needsYou.isEmpty)
        XCTAssertEqual(s.pluginLine, "Coding agents on nezopt")
    }

    func testAnActionRefetchesEvenWhileAFetchIsUnderway() async throws {
        // The slow reply keeps the first fetch in flight across the swipe. This is the case where a
        // plain refresh() returned at once and left the row stale until the next poll.
        let s = store { request in
            if request.url?.path.hasSuffix("/stop") == true { return StubURLProtocol.Reply(body: "{}") }
            Thread.sleep(forTimeInterval: 0.3)
            return StubURLProtocol.Reply(body: AgentsOverviewTests.overviewJSON)
        }
        let first = Task { await s.refresh() }
        try? await Task.sleep(for: .milliseconds(80))
        await s.stop("agt_a")
        await first.value
        let asked = paths()
        XCTAssertEqual(asked.filter { $0.hasSuffix("/agents/overview") }.count, 2, "the action's fetch follows the one in flight")
        XCTAssertEqual(asked.filter { $0.hasSuffix("/agents/agt_a/stop") }.count, 1)
        XCTAssertTrue(asked.last?.hasSuffix("/agents/overview") ?? false, "and the last thing asked is the fresh list")
    }

    // MARK: - The refresh policy (§4.5)

    func testTwoStateEventsInsideTheWindowAreOneFetch() async throws {
        let s = try await loaded()
        let snapshot = try Fixtures.decode(AgentSnapshot.self, AgentsTests.snapshotJSON(id: "agt_a"))
        let before = StubURLProtocol.requests.count
        s.noteStreamEvent(.state(snapshot))
        s.noteStreamEvent(.state(snapshot))
        XCTAssertEqual(StubURLProtocol.requests.count, before, "no fetch inside the debounce window")
        try? await Task.sleep(for: .seconds(1))
        XCTAssertEqual(StubURLProtocol.requests.count, before + 1, "two events are one fetch")
    }

    func testAnUnknownAgentDoesNotWakeTheScreen() async throws {
        let s = try await loaded()
        let snapshot = try Fixtures.decode(AgentSnapshot.self, AgentsTests.snapshotJSON(id: "agt_zzzz"))
        let row = try Fixtures.decode(AgentTimelineRow.self, """
        {"seq":1,"timestamp":"2026-12-02T12:00:00Z","item":{"type":"assistant_message","text":"hi","messageId":"a"}}
        """)
        let before = StubURLProtocol.requests.count
        s.noteStreamEvent(.state(snapshot))
        s.noteStreamEvent(.deleted(agentId: "agt_a"))
        s.noteStreamEvent(.timeline(agentId: "agt_a", row: row, epoch: "ep1"))
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(StubURLProtocol.requests.count, before, "only a known agent or a reset is worth a fetch")
    }

    func testAResetAlwaysRefetches() async throws {
        let s = try await loaded()
        let before = StubURLProtocol.requests.count
        s.noteStreamEvent(.reset)
        try? await Task.sleep(for: .seconds(1))
        XCTAssertEqual(StubURLProtocol.requests.count, before + 1)
    }

    func testTheFloorHoldsTwoFetchesApart() async throws {
        let s = store({ _ in StubURLProtocol.Reply(body: Self.overviewJSON) }, debounce: .milliseconds(20), floorSeconds: 6)
        await s.refresh()
        let before = StubURLProtocol.requests.count
        s.noteStreamEvent(.reset)
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(StubURLProtocol.requests.count, before, "the floor is still counting")
    }

    func testAScreenThatIsGoneAsksForNothing() async throws {
        let s = store { _ in StubURLProtocol.Reply(body: Self.overviewJSON) }
        s.setActive(false)
        await s.refresh()
        XCTAssertEqual(StubURLProtocol.requests.count, 0, "nothing is asked for while the screen is down")
    }

    func testAScheduledRefetchDiesWithTheScreen() async throws {
        let s = store { _ in StubURLProtocol.Reply(body: Self.overviewJSON) }
        s.noteStreamEvent(.reset)
        s.setActive(false)
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(StubURLProtocol.requests.count, 0, "the debounced fetch must not outlive the screen that armed it")
    }

    func testResetClearsEverything() async throws {
        let s = try await loaded()
        s.filter = .failed
        s.actionError = "nope"
        s.reset()
        XCTAssertFalse(s.active, "signing out is not a screen looking at data")
        XCTAssertNil(s.payload)
        XCTAssertTrue(s.fallbackItems.isEmpty)
        XCTAssertFalse(s.loaded)
        XCTAssertFalse(s.unavailable)
        XCTAssertNil(s.filter)
        XCTAssertFalse(s.showArchived)
        XCTAssertNil(s.loadError)
        XCTAssertNil(s.actionError)
        XCTAssertTrue(s.needsYou.isEmpty)
        XCTAssertEqual(s.counts, OverviewCounts(), "the strip goes back to zeros")
    }

    // MARK: - English and Danish (§4.8)

    /// Every string this screen speaks, exactly as it is written in the source. A label composed at
    /// runtime ("Queued · 2", the count in the failure header) is not a key and is not here, and
    /// neither is "Claude session": beside the provider ids it sits among, it is a name.
    private static let spoken = [
        "Needs you", "Queued", "Running", "Verifying", "Merging", "Succeeded",
        "Ended with nothing left", "Failed", "Lost", "Stopped", "Idle",
        "Runs", "Agents", "Loose", "Failed recently",
        "Show more", "Show less", "Show archived",
        "No archived agents", "No agents in the last 3 days",
        "Start one from Secretary Code or ask Lucina.",
        "This server doesn't offer Agents yet.",
        "host unknown", "no orchestrator recorded", "no lead, no session, no parent recorded",
        "more runs hidden", "more agents hidden", "more groups hidden", "pull to widen",
        "orchestrated by", "declared by", "subagent of", "started by",
        "Coding agents on nezopt", "%lld need you", "%lld running",
        "Stop", "Archive",
        "Filter", "Live", "Loading", "Live updates on", "Counts by state",
    ]

    /// §4.8: the screen speaks English and Danish, never Italian. The catalog is a build input rather
    /// than a bundle resource, so this reads it beside these sources and skips when it is not there.
    /// Nothing here goes through `String(localized:)`: the keys are the literals from the source, and
    /// the file is read as JSON, so the result is the same in whatever language a run happens to use.
    func testEveryStringTheScreenSpeaksHasItsDanishInTheCatalog() throws {
        let catalog = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()  // ios/SecretaryTests
            .deletingLastPathComponent()  // ios
            .appendingPathComponent("Secretary/Resources/Localizable.xcstrings")
        guard let data = FileManager.default.contents(atPath: catalog.path),
              let document = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let strings = document["strings"] as? [String: Any] else {
            throw XCTSkip("no Localizable.xcstrings beside these sources")
        }
        XCTAssertEqual(document["sourceLanguage"] as? String, "en", "the screen is written in English")
        for key in Self.spoken {
            guard let entry = strings[key] as? [String: Any] else {
                XCTFail("the screen says \"\(key)\" and the catalog has no entry for it")
                continue
            }
            let localizations = entry["localizations"] as? [String: Any] ?? [:]
            let unit = (localizations["da"] as? [String: Any])?["stringUnit"] as? [String: Any]
            XCTAssertNotNil((unit?["value"] as? String)?.trimmedNonEmpty,
                            "\"\(key)\" has no Danish translation (\(localizations.keys.sorted()))")
        }
    }
}
