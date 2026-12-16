import Foundation
import Observation

// What the native trading screen holds: the desk's numbers, the meter for one symbol, the signals, the proposals
// waiting on the owner, the watchlist and the journal. Every call is the plugin's own, made through the gateway by
// TradingClient. Nothing here is cached to disk — the desk is live, and a stale portfolio is worse than a spinner.

/// The six sections of the screen.
enum TradingTab: String, CaseIterable, Identifiable, Sendable {
    case desk, meter, signals, proposals, strategies, journal

    var id: String { rawValue }

    var title: String {
        switch self {
        case .desk: return "Desk"
        case .meter: return "Meter"
        case .signals: return "Signals"
        case .proposals: return "Proposals"
        case .strategies: return "Watchlist"
        case .journal: return "Journal"
        }
    }

    var icon: String {
        switch self {
        case .desk: return "chart.bar.xaxis"
        case .meter: return "gauge.with.dots.needle.50percent"
        case .signals: return "antenna.radiowaves.left.and.right"
        case .proposals: return "tray.full"
        case .strategies: return "star"
        case .journal: return "book"
        }
    }
}

/// The three lists the journal keeps.
enum TradingJournalSection: String, CaseIterable, Identifiable, Sendable {
    case orders, fills, decisions

    var id: String { rawValue }

    var title: String {
        switch self {
        case .orders: return "Orders"
        case .fills: return "Fills"
        case .decisions: return "Decisions"
        }
    }

    var icon: String {
        switch self {
        case .orders: return "list.bullet.rectangle"
        case .fills: return "checkmark.seal"
        case .decisions: return "brain.head.profile"
        }
    }
}

/// An approval the owner started and has not finished: the order, the code that proves it, and how long the
/// code is good for.
struct TradingPendingApproval: Identifiable, Equatable, Sendable {
    var proposal: TradingProposal
    var code: String
    var expiresAt: Date?

    var id: String { proposal.id }
}

/// How a confirmation ended. `unknown` never offers a second try: the order may already be at the exchange.
enum TradingConfirmOutcome: Equatable, Sendable {
    case placed(String)
    case failed(String)
    case unknown
}

/// The desk's whole screen state.
@Observable
@MainActor
final class TradingStore {
    @ObservationIgnored private let makeClient: () -> TradingClient?
    /// Bumped by every read, so an answer that arrives late for a symbol the owner has left is dropped.
    @ObservationIgnored private var generation = 0

    var tab: TradingTab = .desk
    var proposalFilter: TradingProposalFilter = .open
    var journalSection: TradingJournalSection = .orders
    var selectedSymbol: String?

    private(set) var overview: TradingOverview?
    private(set) var watchlist = TradingWatchlist.empty
    private(set) var strategies: [TradingStrategy] = []
    private(set) var meter: TradingMeter?
    private(set) var signals: [TradingSignalItem] = []
    private(set) var proposals: [TradingProposal] = []
    private(set) var journal: TradingJournal?

    /// Reads in flight: a quick tab switch must not turn the spinner off while the first read is still running.
    @ObservationIgnored private var activeReads = 0
    private(set) var isLoading = false
    /// A call the owner set off and has to wait on, by name: a row's cancel, a proposal's approval.
    private(set) var busy: Set<String> = []
    var error: String?
    var pendingApproval: TradingPendingApproval?
    var confirmOutcome: TradingConfirmOutcome?
    var hasLoaded = false
    /// The watchlist on the screen and the one the server has. Save sends the difference.
    var isEditingWatchlist = false
    private(set) var draftWatch: [TradingWatchItem] = []

    init(client: @escaping () -> TradingClient?) {
        self.makeClient = client
    }

    // MARK: What is on screen

    var baseCurrency: String { overview?.policy.baseCurrency ?? "EUR" }

    var openProposalCount: Int { proposals.filter { $0.canApprove }.count }

    var watchSymbols: [String] {
        Array(Set(watchlist.items.map(\.symbol))).sorted()
    }

    var watchVenues: [String] {
        let named = watchlist.items.map(\.venue).filter { !$0.isEmpty }
        let known = overview?.venues.map(\.venue) ?? []
        return Array(Set(named + known)).sorted()
    }

    /// The symbol the meter is read for: what the owner picked, or the first on the watchlist.
    var meterSymbol: String? {
        if let selectedSymbol, watchSymbols.contains(selectedSymbol) { return selectedSymbol }
        return watchSymbols.first
    }

    /// The strategies following one symbol, which is what the meter is asked about.
    func strategies(for symbol: String) -> [String] {
        watchlist.items.filter { $0.symbol == symbol }.flatMap(\.strategies)
    }

    func isBusy(_ key: String) -> Bool { busy.contains(key) }

    // MARK: Reads

    /// The first look: the desk, the two lists every section needs, and the tray the Proposals pill counts.
    func start() async {
        guard !isLoading else { return }
        beginLoad()
        defer { endLoad() }
        do {
            guard let client = makeClient() else {
                error = TradingClient.unreachableMessage
                return
            }
            generation += 1
            let mine = generation
            async let numbers = client.overview()
            async let items = client.watchlist()
            async let registry = client.strategies()
            // The tray is read with the desk in one round-trip, but a proposals hiccup must not break the Desk
            // load, so its failure is not fatal here and never overwrites the error below.
            async let tray = proposalsQuietly(client)
            let (desk, list, every) = try await (numbers, items, registry)
            let open = await tray
            guard mine == generation else { return }
            overview = desk
            watchlist = list
            draftWatch = list.items
            strategies = every
            if let open { proposals = open }
            hasLoaded = true
            error = nil
        } catch {
            guard !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    /// Pull to refresh, and the toolbar's arrow: whatever the section on screen is made of.
    func refresh() async {
        guard !isLoading else { return }
        beginLoad()
        defer { endLoad() }
        do {
            guard let client = makeClient() else {
                error = TradingClient.unreachableMessage
                return
            }
            switch tab {
            case .desk:
                overview = try await client.overview()
            case .meter:
                if let symbol = meterSymbol { meter = try await client.meter(symbol: symbol, strategies: strategies(for: symbol)) }
            case .signals:
                signals = try await client.signals()
            case .proposals:
                proposals = try await client.proposals(status: proposalFilter)
            case .strategies:
                let items = try await client.watchlist()
                watchlist = items
                if !isEditingWatchlist { draftWatch = items.items }
                strategies = try await client.strategies()
            case .journal:
                journal = try await client.journal()
            }
            error = nil
            hasLoaded = true
        } catch {
            guard !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    func loadProposals() async {
        guard let client = makeClient() else { return }
        beginLoad()
        defer { endLoad() }
        do {
            proposals = try await client.proposals(status: proposalFilter)
            error = nil
        } catch {
            guard !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    func loadJournal() async {
        guard let client = makeClient() else { return }
        beginLoad()
        defer { endLoad() }
        do {
            journal = try await client.journal()
            error = nil
        } catch {
            guard !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    func loadSignals() async {
        guard let client = makeClient() else { return }
        beginLoad()
        defer { endLoad() }
        do {
            signals = try await client.signals()
            error = nil
        } catch {
            guard !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    /// The meter, read again for a symbol the owner picked.
    func select(symbol: String) async {
        guard let client = makeClient() else { return }
        selectedSymbol = symbol
        meter = nil
        generation += 1
        let mine = generation
        beginLoad()
        defer { endLoad() }
        do {
            let reply = try await client.meter(symbol: symbol, strategies: strategies(for: symbol))
            guard mine == generation else { return }
            meter = reply
            error = nil
        } catch {
            guard mine == generation, !wasCancelled(error) else { return }
            self.error = sentence(for: error)
        }
    }

    // MARK: Writes

    /// Taking an order back off the exchange.
    func cancelOrder(venue: String, orderId: String) async {
        guard let client = makeClient() else { return }
        let key = "cancel:\(venue):\(orderId)"
        busy.insert(key)
        defer { busy.remove(key) }
        do {
            try await client.cancelOrder(venue: venue, orderId: orderId)
            error = nil
            // The desk's own list is the one that says whether it came off, so it is read again.
            overview = try await client.overview()
        } catch {
            self.error = sentence(for: error)
        }
    }

    private func loadOverviewQuietly(_ client: TradingClient) async throws {
        overview = try await client.overview()
    }

    /// "Ask Lucina": the desk looks again and comes back with what it would do now.
    func askLucina(withProtectiveStop: Bool) async {
        guard let client = makeClient() else { return }
        busy.insert("refresh")
        defer { busy.remove("refresh") }
        beginLoad()
        defer { endLoad() }
        do {
            proposals = try await client.refreshProposals(withProtectiveStop: withProtectiveStop)
            proposalFilter = .open
            error = nil
        } catch {
            self.error = sentence(for: error)
        }
    }

    func createProposal(_ request: TradingProposalRequest) async -> Bool {
        guard let client = makeClient() else { return false }
        busy.insert("create")
        defer { busy.remove("create") }
        do {
            let made = try await client.createProposal(request)
            proposals = [made] + proposals.filter { $0.id != made.id }
            proposalFilter = .open
            error = nil
            return true
        } catch {
            self.error = sentence(for: error)
            return false
        }
    }

    /// The first half of an approval. The code it answers with opens the sheet that finishes it.
    func approve(_ proposal: TradingProposal) async -> Bool {
        guard let client = makeClient() else { return false }
        let key = "approve:\(proposal.id)"
        busy.insert(key)
        defer { busy.remove(key) }
        confirmOutcome = nil
        do {
            let reply = try await client.approve(proposalId: proposal.id)
            guard let confirm = reply.confirm, !confirm.code.isEmpty else {
                error = "The desk approved the order but sent no code back. Look on the Desk before trying again."
                return false
            }
            if let updated = reply.proposal { replace(updated) }
            pendingApproval = TradingPendingApproval(proposal: reply.proposal ?? proposal,
                                                     code: confirm.code,
                                                     expiresAt: confirm.expiresAtDate ?? Date().addingTimeInterval(60))
            error = nil
            return true
        } catch {
            self.error = sentence(for: error)
            return false
        }
    }

    /// The second half. Whether the order went through is the venue's answer, and it may be no answer at all.
    func confirm(code: String) async {
        if case .placed = confirmOutcome { return }
        if case .unknown = confirmOutcome { return }
        guard let client = makeClient(), let approval = pendingApproval else { return }
        let entered = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !entered.isEmpty else { return }
        busy.insert("confirm")
        defer { busy.remove("confirm") }
        do {
            let reply = try await client.confirm(proposalId: approval.proposal.id, code: entered)
            if let updated = reply.proposal { replace(updated) }
            confirmOutcome = Self.outcome(order: reply.order, proposal: reply.proposal)
            try? await loadOverviewQuietly(client)
        } catch let failure as TradingCallError {
            // A definite 4xx refusal (wrong code, expired) can be tried again. Any transport drop, timeout,
            // 5xx, or unreadable 2xx body may still have reached the exchange: never resend it.
            let uncertain = failure.code == "decoding"
                || failure.status == 0
                || failure.status == 408
                || failure.status == 425
                || failure.status >= 500
            confirmOutcome = uncertain ? .unknown : .failed(failure.sentence)
        } catch {
            confirmOutcome = .unknown
            self.error = sentence(for: error)
        }
    }

    /// What a confirmation ended as, in the owner's words.
    static func outcome(order: TradingOrderStatus?, proposal: TradingProposal?) -> TradingConfirmOutcome {
        if let order {
            if order.isPlaced {
                let id = order.orderId ?? order.symbol ?? order.status ?? "the exchange"
                return .placed("Order \(id) is at the venue.")
            }
            if order.isFailed { return .failed(order.error ?? "The venue refused the order (\(order.status ?? "refused")).") }
            return .unknown
        }
        switch proposal?.status.lowercased() {
        case "approved", "confirmed", "placed", "filled", "open":
            return .placed("The order was sent. The Desk shows what came of it.")
        case "rejected", "failed", "expired", "cancelled", "canceled":
            return .failed(proposal?.error ?? "The desk did not send the order.")
        default:
            return .unknown
        }
    }

    func reject(_ proposal: TradingProposal) async {
        guard let client = makeClient() else { return }
        let key = "reject:\(proposal.id)"
        busy.insert(key)
        defer { busy.remove(key) }
        do {
            let reply = try await client.reject(proposalId: proposal.id)
            if let updated = reply.proposal {
                replace(updated)
            } else {
                proposals.removeAll { $0.id == proposal.id }
            }
            error = nil
        } catch {
            self.error = sentence(for: error)
        }
    }

    func saveWatchlist() async -> Bool {
        guard let client = makeClient() else { return false }
        busy.insert("save")
        defer { busy.remove("save") }
        beginLoad()
        defer { endLoad() }
        let sent = draftWatch
        do {
            let reply = try await client.saveWatchlist(sent)
            let echoed = reply.items
            watchlist = TradingWatchlist(items: echoed.isEmpty ? sent : echoed)
            draftWatch = echoed.isEmpty ? sent : echoed
            isEditingWatchlist = false
            error = nil
            return true
        } catch {
            self.error = sentence(for: error)
            return false
        }
    }

    // MARK: The watchlist the owner is writing

    var watchChanges: Bool { draftWatch != watchlist.items }

    func addWatch(symbol: String, venue: String, strategies chosen: [String]) {
        let clean = symbol.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !clean.isEmpty else { return }
        if let at = draftWatch.firstIndex(where: { $0.symbol == clean && $0.venue == venue }) {
            draftWatch[at].strategies = chosen
        } else {
            draftWatch.append(TradingWatchItem(symbol: clean, venue: venue, strategies: chosen))
        }
        isEditingWatchlist = true
    }

    func removeWatch(_ item: TradingWatchItem) {
        draftWatch.removeAll { $0.id == item.id }
        isEditingWatchlist = true
    }

    func setStrategy(_ id: String, on symbol: String, venue: String) {
        guard let at = draftWatch.firstIndex(where: { $0.symbol == symbol && $0.venue == venue }) else { return }
        let known = draftWatch[at].strategies
        draftWatch[at].strategies = known.contains(id) ? known.filter { $0 != id } : known + [id]
        isEditingWatchlist = true
    }

    func hasStrategy(_ id: String, on item: TradingWatchItem) -> Bool { item.strategies.contains(id) }

    func resetWatchlist() {
        draftWatch = watchlist.items
        isEditingWatchlist = false
    }

    // MARK: Small helpers

    private func replace(_ proposal: TradingProposal) {
        if let at = proposals.firstIndex(where: { $0.id == proposal.id }) {
            proposals[at] = proposal
        } else {
            proposals.insert(proposal, at: 0)
        }
    }

    /// The tray for the Proposals pill, read without ever throwing: a proposals hiccup is not a Desk failure.
    private func proposalsQuietly(_ client: TradingClient) async -> [TradingProposal]? {
        try? await client.proposals(status: proposalFilter)
    }

    private func beginLoad() {
        activeReads += 1
        isLoading = true
    }

    private func endLoad() {
        activeReads = max(0, activeReads - 1)
        isLoading = activeReads > 0
    }

    private func wasCancelled(_ error: Error) -> Bool {
        if error is CancellationError { return true }
        if let urlError = error as? URLError, urlError.code == .cancelled { return true }
        let failure = error as NSError
        return failure.domain == NSURLErrorDomain && failure.code == NSURLErrorCancelled
    }

    /// The desk's own sentence for a refusal; anything else this app cannot name says so in its words.
    private func sentence(for error: Error) -> String {
        if let failure = error as? TradingCallError { return failure.sentence }
        return APIError.wrap(error).userMessage
    }
}
