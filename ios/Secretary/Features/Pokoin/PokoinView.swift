import SwiftUI

private struct PokoinLive: ViewModifier {
    let store: PokoinStore
    @Environment(\.scenePhase) private var phase

    func body(content: Content) -> some View {
        content.task(id: phase) {
            guard phase == .active else { return }
            await store.load()
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(60))
                if Task.isCancelled { break }
                await store.load()
            }
        }
    }
}

struct PokoinView: View {
    @Environment(PokoinStore.self) private var store

    var body: some View {
        @Bindable var store = store
        ScrollView {
            VStack(alignment: .leading, spacing: LucinaTokens.Space.lg) {
                header
                if let overview = store.overview {
                    switch store.tab {
                    case .overview:
                        attentionSection(overview)
                        kpiGrid(overview)
                        dumpsCard(overview.dumps)
                        fleetCard(overview.fleet)
                    case .dumps:
                        dumpsCard(overview.dumps)
                    case .fleet:
                        fleetCard(overview.fleet)
                    case .servers:
                        serversSection(overview)
                    case .users:
                        usersSection(overview)
                    }
                } else if let error = store.error {
                    ErrorBanner(message: error) { Task { await store.load(fresh: true) } }
                } else {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading Pokoin status…")
                            .foregroundStyle(Theme.textSecondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.vertical, 32)
                }
            }
            .padding(.horizontal, LucinaTokens.Space.gutter)
            .padding(.vertical, LucinaTokens.Space.md)
        }
        .background(Theme.page.ignoresSafeArea())
        .tint(Theme.accent)
        .navigationTitle(Text("Pokoin"))
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { await store.load(fresh: true) }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                if store.isLoading {
                    ProgressView().accessibilityLabel(Text("Refreshing"))
                } else {
                    Button { Task { await store.load(fresh: true) } } label: { Image(systemName: "arrow.clockwise") }
                        .accessibilityLabel(Text("Refresh"))
                }
            }
        }
        .modifier(PokoinLive(store: store))
        .accessibilityIdentifier("pokoinScreen")
    }

    private var header: some View {
        @Bindable var store = store
        let dotState: ServerHealth = store.overview?.overall ?? (store.error != nil ? .crit : .unknown)
        let titleText: String = {
            guard let o = store.overview else {
                return store.error != nil ? String(localized: "Pokoin unreachable") : String(localized: "Loading…")
            }
            return o.needCount == 0
                ? String(localized: "All Pokoin systems healthy")
                : String(localized: "\(o.needCount) need attention")
        }()

        return VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            HStack(spacing: 10) {
                ServerDot(state: dotState, size: 12)
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: titleText)
                        .font(LucinaTokens.Fonts.headline)
                        .foregroundStyle(Theme.text)
                    if let ago = ServerText.ago(store.overview?.generatedDate ?? store.loadedAt, now: Date()) {
                        Text("Updated \(ago)")
                            .font(LucinaTokens.Fonts.caption2)
                            .foregroundStyle(Theme.textSecondary)
                    }
                }
                Spacer(minLength: 0)
            }
            if let error = store.error, store.overview != nil {
                Text("Couldn't refresh: \(error)")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.warning)
            }
            if let failed = store.overview?.failedSources, !failed.isEmpty {
                let text = failed.map { [$0.name, $0.error].compactMap { $0 }.joined(separator: ": ") }.joined(separator: ", ")
                Text("Unavailable: \(text)")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
            }
            Picker(selection: $store.tab) {
                ForEach(PokoinTab.allCases) { tab in
                    Text(verbatim: tab.title).tag(tab)
                }
            } label: {
                Text("Pokoin section")
            }
            .pickerStyle(.segmented)
        }
    }

    @ViewBuilder
    private func attentionSection(_ overview: PokoinOverview) -> some View {
        if overview.attention.isEmpty {
            Card {
                HStack(spacing: 10) {
                    ServerDot(state: .ok, size: 10)
                    Text("Nothing needs attention right now")
                        .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                        .foregroundStyle(Theme.text)
                    Spacer(minLength: 0)
                }
            }
        } else {
            Card(spacing: 10) {
                Text("Needs attention")
                    .font(LucinaTokens.Fonts.headline)
                    .foregroundStyle(Theme.text)
                ForEach(overview.attention) { item in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(alignment: .top, spacing: 8) {
                            ServerDot(state: item.severity, size: 9).padding(.top, 5)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(verbatim: item.title)
                                    .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                                    .foregroundStyle(Theme.text)
                                Text(verbatim: item.summary)
                                    .font(LucinaTokens.Fonts.caption)
                                    .foregroundStyle(Theme.textSecondary)
                            }
                            Spacer(minLength: 0)
                        }
                        if let raw = item.actionUrl, let url = URL(string: raw) {
                            Link(destination: url) {
                                Label(item.actionLabel ?? "Open voxl", systemImage: "arrow.up.right.square")
                                    .font(LucinaTokens.Fonts.caption.weight(.semibold))
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    }
                    .padding(10)
                    .background(Theme.field, in: RoundedRectangle(cornerRadius: 10))
                }
            }
        }
    }

    private func kpiGrid(_ overview: PokoinOverview) -> some View {
        let dumpsOk = overview.dumps.filter { $0.status == .ok }.count
        return LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 12) {
            kpiTile("Dumps SLO", "\(dumpsOk)/\(overview.dumps.count)", "within SLO")
            kpiTile("CM Workers", "\(overview.fleet.activeWorkers)/\(overview.fleet.workers.count)", "\(PokoinFormat.compact(overview.fleet.totalCompleted)) pages")
            kpiTile("API Latency", overview.api.latencyMs.map { "\($0) ms" } ?? "—", overview.api.ready ? "readyz OK" : "degraded")
            kpiTile("Listings", PokoinFormat.compact(overview.marketplace.activeListings), "\(overview.marketplace.activeSellers) sellers")
            kpiTile("Sessions 24h", PokoinFormat.compact(overview.users.sessions24h), "\(overview.users.searches24h) searches")
            kpiTile("UI Errors 24h", PokoinFormat.compact(overview.users.uiErrors24h), "\(overview.users.uiErrors7d) in 7d")
        }
    }

    private func kpiTile(_ label: String, _ value: String, _ sub: String) -> some View {
        Card(spacing: 4) {
            Text(verbatim: label)
                .font(LucinaTokens.Fonts.caption)
                .foregroundStyle(Theme.textSecondary)
            Text(verbatim: value)
                .font(.title3.weight(.bold).monospacedDigit())
                .foregroundStyle(Theme.text)
            Text(verbatim: sub)
                .font(LucinaTokens.Fonts.caption2)
                .foregroundStyle(Theme.textSecondary)
        }
    }

    private func dumpsCard(_ dumps: [PokoinDump]) -> some View {
        Card(spacing: 10) {
            Text("Price Dumps & Auto-Pricer")
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.text)
            if dumps.isEmpty {
                Text("No dump telemetry received yet.")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
            } else {
                ForEach(dumps) { dump in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            ServerDot(state: dump.status, size: 9)
                            Text(verbatim: dump.label)
                                .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                                .foregroundStyle(Theme.text)
                            Spacer(minLength: 0)
                            ServerChip(text: PokoinFormat.age(dump.ageSecs), tint: ServerColors.state(dump.status))
                        }
                        HStack(spacing: 10) {
                            Text("\(PokoinFormat.compact(dump.rowsTotal)) rows")
                            if let r24 = dump.rows24h { Text("\(PokoinFormat.compact(r24)) in 24h") }
                            if let games = dump.gamesCount { Text("\(games) TCGs") }
                            Text("\(dump.slaSecs / 3600)h SLO")
                        }
                        .font(LucinaTokens.Fonts.caption2)
                        .foregroundStyle(Theme.textSecondary)
                    }
                    .padding(10)
                    .background(Theme.field, in: RoundedRectangle(cornerRadius: 10))
                }
            }
        }
    }

    private func fleetCard(_ fleet: PokoinFleet) -> some View {
        let tierOrder: [(String, String)] = [
            ("urgent", "Urgent"),
            ("daily", "Daily (Tier 1)"),
            ("weekly", "Weekly (Tier 2)"),
            ("catalog", "Catalog (Tier 3)"),
        ]
        return Card(spacing: 12) {
            Text("Cardmarket Scraper Fleet")
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.text)
            HStack(spacing: 12) {
                Text("Active: \(fleet.activeWorkers)")
                Text("Pages: \(PokoinFormat.compact(fleet.totalCompleted))")
                Text("Saved: \(PokoinFormat.compact(fleet.siblingsAutoSatisfied))")
            }
            .font(LucinaTokens.Fonts.caption)
            .foregroundStyle(Theme.textSecondary)

            ForEach(tierOrder, id: \.0) { key, title in
                if let q = fleet.queue[key] {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(verbatim: title).font(LucinaTokens.Fonts.caption.weight(.semibold))
                            Spacer(minLength: 0)
                            Text("\(Int((q.doneFraction * 100).rounded()))% · \(PokoinFormat.compact(q.due)) due")
                                .font(LucinaTokens.Fonts.caption2)
                                .foregroundStyle(Theme.textSecondary)
                        }
                        ProgressView(value: q.doneFraction)
                    }
                }
            }

            ForEach(fleet.workers) { w in
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        ServerDot(state: w.health, size: 9)
                        Text(verbatim: w.workerId).font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                        Spacer(minLength: 0)
                        ServerChip(text: w.state, tint: ServerColors.state(w.health))
                    }
                    HStack(spacing: 10) {
                        if let ip = w.publicIp { Text("IP \(ip)") }
                        Text("\(PokoinFormat.compact(w.pagesToday)) pages")
                        Text("\(PokoinFormat.compact(w.offersWrittenToday)) offers")
                    }
                    .font(LucinaTokens.Fonts.caption2)
                    .foregroundStyle(Theme.textSecondary)
                    if let reason = w.lastReason, !reason.isEmpty {
                        Text(verbatim: reason)
                            .font(LucinaTokens.Fonts.caption2)
                            .foregroundStyle(Theme.warning)
                    }
                    if let raw = w.voxlUrl, let url = URL(string: raw) {
                        Link(destination: url) {
                            Label("Open voxl", systemImage: "arrow.up.right.square")
                                .font(LucinaTokens.Fonts.caption.weight(.semibold))
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }
                .padding(10)
                .background(Theme.field, in: RoundedRectangle(cornerRadius: 10))
            }
        }
    }

    private func serversSection(_ overview: PokoinOverview) -> some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 12) {
                kpiTile("API Latency", overview.api.latencyMs.map { "\($0) ms" } ?? "—", overview.api.release)
                kpiTile("Postgres", "\(overview.database.pgActiveConnections ?? 0)/\(overview.database.pgTotalConnections ?? 0)", PokoinFormat.bytes(overview.database.pgDatabaseSizeBytes))
            }
            Card(spacing: 10) {
                Text("Pokoin Hosts")
                    .font(LucinaTokens.Fonts.headline)
                    .foregroundStyle(Theme.text)
                if overview.hosts.isEmpty {
                    Text("No Pokoin host snapshots available yet.")
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                } else {
                    ForEach(overview.hosts) { h in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                ServerDot(state: h.state, size: 9)
                                Text(verbatim: h.id).font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                                Spacer(minLength: 0)
                                ServerChip(text: h.role)
                            }
                            HStack(spacing: 10) {
                                if let l1 = h.load.first { Text(String(format: "Load %.2f", l1)) }
                                if let mem = h.memUsedPct { Text("RAM \(Int(mem.rounded()))%") }
                                if let temp = h.tctl { Text("\(Int(temp.rounded())) °C") }
                                if let up = h.uptime { Text("up \(up)") }
                            }
                            .font(LucinaTokens.Fonts.caption2)
                            .foregroundStyle(Theme.textSecondary)
                        }
                        .padding(10)
                        .background(Theme.field, in: RoundedRectangle(cornerRadius: 10))
                    }
                }
            }
        }
    }

    private func usersSection(_ overview: PokoinOverview) -> some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 12) {
                kpiTile("Sessions 24h", PokoinFormat.compact(overview.users.sessions24h), "\(overview.users.sessions7d) in 7d")
                kpiTile("Searches 24h", PokoinFormat.compact(overview.users.searches24h), "\(overview.users.zeroResultSearches24h) zero-result")
                kpiTile("Card Views 24h", PokoinFormat.compact(overview.users.cardViews24h), "\(overview.users.cardClicks24h) clicks")
                kpiTile("Listings", PokoinFormat.compact(overview.marketplace.activeListings), "\(overview.marketplace.activeSellers) sellers")
            }
            Card(spacing: 8) {
                Text("Top Searches (7d)")
                    .font(LucinaTokens.Fonts.headline)
                    .foregroundStyle(Theme.text)
                if overview.users.topSearches7d.isEmpty {
                    Text("No searches recorded in the last 7 days.")
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                } else {
                    ForEach(overview.users.topSearches7d) { term in
                        HStack {
                            Text(verbatim: term.query).font(LucinaTokens.Fonts.subheadline)
                            Spacer(minLength: 0)
                            ServerChip(text: "\(term.count)")
                        }
                    }
                }
            }
        }
    }
}
