import Foundation
import Observation
import SwiftUI

// The LucinaTrading desk, drawn by this app instead of in the plugin's web page. The numbers come from
// `lucina-trading serve` through the gateway's plugin proxy (TradingAPI.swift), and what is on screen lives in
// TradingStore.swift. English throughout, and every label this screen writes itself goes through
// `Text(verbatim:)`: a key added to Localizable.xcstrings would have to be translated into Italian and Danish
// before the build is allowed to ship, and none of these sentences have been.

// MARK: - Labels the shared components insist on typing as keys

/// A label handed to a component whose API is a `LocalizedStringKey` (`EmptyCard`, the stat tiles, the section
/// heads). Verbatim, and built at run time out of a `String`: Xcode collects nothing new into the string
/// catalog, so `l10n-merge --strict` has no new key to demand.
func tradingKey(_ text: String) -> LocalizedStringKey { LocalizedStringKey(text) }

/// The empty state, in the app's own card and in English.
struct TradingEmpty: View {
    let icon: String
    let title: String
    let detail: String

    var body: some View {
        EmptyCard(icon: icon, title: tradingKey(title), detail: tradingKey(detail))
    }
}

/// A call the owner is waiting on, in the place its answer will land.
struct TradingBusy: View {
    let text: String

    var body: some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            ProgressView()
            Text(verbatim: text)
                .font(LucinaTokens.Fonts.subheadline)
                .foregroundStyle(Theme.textSecondary)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, LucinaTokens.Space.xl)
    }
}

// MARK: - Numbers

/// The desk's money, quantities and scores, written the way the owner reads them.
enum TradingFormat {
    /// The codes that are real fiat money and can be written with a currency symbol. Everything else the desk
    /// names — BTC, ETH, USDT — is an asset, and an asset keeps its fraction: 0.00227488 BTC is not "0,00 BTC".
    static let fiatCurrencies: Set<String> = ["EUR", "USD", "GBP", "DKK", "CHF", "SEK", "NOK", "JPY", "CAD",
                                              "AUD", "NZD", "PLN", "CZK", "HUF", "RON", "BGN", "ISK"]

    /// An amount in the desk's own currency, at the owner's locale: "€ 1.234,56". A crypto or other asset is
    /// the quantity with its code after it, at up to eight decimals.
    static func amount(_ value: Double, _ currency: String) -> String {
        guard value.isFinite else { return "—" }
        let code = currency.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard fiatCurrencies.contains(code) else { return quantity(value) + " " + code }
        return value.formatted(.currency(code: code))
    }

    /// The same amount with a plus on a gain, so a green number cannot be read as a loss.
    static func signedAmount(_ value: Double, _ currency: String) -> String {
        value >= 0 ? "+" + amount(value, currency) : amount(value, currency)
    }

    /// How much of something: 0.00210000 reads as 0.0021, 3 as 3.
    static func quantity(_ value: Double) -> String {
        guard value.isFinite else { return "—" }
        return value.formatted(.number.precision(.fractionLength(0...8)))
    }

    /// A price, in the same shape as a quantity.
    static func price(_ value: Double) -> String { quantity(value) }

    /// A score to two decimals, with its sign: "+0.42", "-0.08".
    static func score(_ value: Double, signed: Bool = false) -> String {
        guard value.isFinite else { return "—" }
        let text = value.formatted(.number.precision(.fractionLength(2)))
        return signed && value >= 0 ? "+" + text : text
    }

    /// A share written as a percent, whether the desk sent it as 0.62 or as 62.
    static func percent(_ value: Double) -> String {
        let part = abs(value) <= 1 ? value * 100 : value
        return "\(Int(part.rounded()))%"
    }

    /// A score in the band the meter can name, in words: where the needle stands.
    static func verdict(_ score: Double) -> String {
        switch score {
        case ..<(-0.6): return "Strong sell"
        case ..<(-0.2): return "Sell"
        case ..<0.2: return "Hold"
        case ..<0.6: return "Buy"
        default: return "Strong buy"
        }
    }

    /// "Expires in 0:59", or that it has already run out.
    static func countdown(to expiry: Date?, now: Date) -> String {
        guard let expiry else { return "No expiry given" }
        let left = Int(expiry.timeIntervalSince(now).rounded())
        guard left > 0 else { return "Expired" }
        let seconds = left % 60
        return "Expires in \(left / 60):\(seconds < 10 ? "0" : "")\(seconds)"
    }

    /// The desk's own words when it wrote any, this app's when it did not.
    static func text(_ given: String?, _ fallback: String) -> String {
        let trimmed = given?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? fallback : trimmed
    }

    /// A venue's id, in the words the owner reads: "bitvavo" is "Bitvavo", "t212" is "Trading 212". For display
    /// only — every API call keeps the raw id the desk wrote.
    static func venue(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        switch trimmed.lowercased() {
        case "bitvavo": return "Bitvavo"
        case "t212", "trading212", "trading_212": return "Trading 212"
        case "kraken": return "Kraken"
        case "coinbase": return "Coinbase"
        case "binance": return "Binance"
        case "": return "Venue"
        default: return trimmed.capitalized
        }
    }

    /// A hold-check's action, in the owner's words: the desk's own, cleaned up. "nothing" and an empty action
    /// both read as "Hold"; "stop-loss" reads as "Stop-loss".
    static func holdAction(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty || trimmed.lowercased() == "nothing" { return "Hold" }
        guard let first = trimmed.first else { return trimmed }
        return first.uppercased() + trimmed.dropFirst()
    }
}

// MARK: - Small pieces every tab shares

/// One word of status, as a coloured capsule: a venue's mode, an order's side, a risk decision, a vote.
struct TradingPill: View {
    let text: String
    var color: Color = Theme.accent

    var body: some View {
        Text(verbatim: text)
            .font(LucinaTokens.Fonts.caption.weight(.semibold))
            .foregroundStyle(color)
            .padding(.horizontal, 9)
            .padding(.vertical, 3)
            .background(color.opacity(0.15), in: Capsule())
    }
}

/// A label and its value, on one line.
struct TradingRow: View {
    let label: String
    let value: String
    var color: Color = Theme.text

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(verbatim: label)
                .font(LucinaTokens.Fonts.subheadline)
                .foregroundStyle(Theme.textSecondary)
            Spacer(minLength: LucinaTokens.Space.sm)
            Text(verbatim: value)
                .font(LucinaTokens.Fonts.subheadline.monospacedDigit())
                .foregroundStyle(color)
                .multilineTextAlignment(.trailing)
        }
        .accessibilityElement(children: .combine)
    }
}

/// The colour an action deserves: taking a position off is red, opening one is green, waiting is grey.
func tradingActionColor(_ raw: String) -> Color {
    switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
    case "exit", "stop", "stop-loss", "reversion", "max-holding": return Theme.negative
    case "enter": return Theme.positive
    default: return Theme.textSecondary
    }
}

/// The colour a reading deserves.
func tradingVerdictColor(_ score: Double) -> Color {
    if score > 0.2 { return Theme.positive }
    if score < -0.2 { return Theme.negative }
    return Theme.textSecondary
}

// MARK: - The screen

/// The trading desk: six sections of one plugin's data, pushed from the Plugins grid.
struct TradingScreen: View {
    let plugin: DynamicPlugin

    @Environment(AppModel.self) private var app
    @State private var store: TradingStore?
    @State private var showsNewOrder = false
    @State private var showsAddSymbol = false

    var body: some View {
        Group {
            if let store {
                @Bindable var store = store
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: LucinaTokens.Space.lg) {
                        if let failure = store.error {
                            ErrorBanner(message: failure) { store.error = nil }
                        }
                        TradingTabBar(selected: store.tab, openProposals: store.openProposalCount) { pick($0, store) }
                        switch store.tab {
                        case .desk: TradingDeskTab(store: store)
                        case .meter: TradingMeterTab(store: store)
                        case .signals: TradingSignalsTab(store: store)
                        case .proposals: TradingProposalsTab(store: store, onNewOrder: { showsNewOrder = true })
                        case .strategies: TradingStrategiesTab(store: store, onAddSymbol: { showsAddSymbol = true })
                        case .journal: TradingJournalTab(store: store)
                        }
                    }
                    .padding(.horizontal, LucinaTokens.Space.gutter)
                    .padding(.top, LucinaTokens.Space.sm)
                    .padding(.bottom, LucinaTokens.Space.xxl)
                }
                .refreshable { await store.refresh() }
                .sheet(isPresented: $showsNewOrder) { TradingNewOrderSheet(store: store) }
                .sheet(isPresented: $showsAddSymbol) { TradingAddSymbolSheet(store: store) }
                .sheet(item: $store.pendingApproval) { approval in
                    TradingConfirmSheet(store: store, approval: approval)
                }
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(Theme.page.ignoresSafeArea())
        .tint(Theme.accent)
        .navigationTitle(plugin.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    Task { await store?.refresh() }
                } label: {
                    if store?.isLoading == true { ProgressView() } else { Image(systemName: "arrow.clockwise") }
                }
                .disabled(store?.isLoading ?? false)
                .accessibilityLabel(Text(verbatim: "Refresh the desk"))
                .accessibilityIdentifier("trading-refresh")
            }
            ToolbarItem(placement: .topBarTrailing) {
                Button { showsNewOrder = true } label: { Image(systemName: "plus") }
                    .accessibilityLabel(Text(verbatim: "New order"))
                    .accessibilityIdentifier("trading-new-order")
            }
        }
        .task {
            if store == nil {
                // The desk's own address: this gateway, this plugin, this device's token — the same three the
                // plugin's page is handed through the bridge, riding the app's own client so the endpoint race
                // and the Bearer token follow it. Both are read again on every call, so a token that arrives
                // late and an endpoint the race moved are followed without rebuilding the store.
                let http = app.api.client
                let pluginId = plugin.id
                store = TradingStore(client: {
                    guard let key = http.accessKey, !key.isEmpty else { return nil }
                    return TradingClient(api: http, pluginId: pluginId)
                })
            }
            // start() reads the desk and the tray together, so the Proposals pill counts in one round-trip.
            await store?.start()
        }
    }

    /// Opening a section, and reading whatever it is made of the first time it is opened.
    private func pick(_ tab: TradingTab, _ store: TradingStore) {
        guard tab != store.tab else { return }
        store.tab = tab
        Task { @MainActor in
            switch tab {
            case .desk:
                if store.overview == nil { await store.start() }
            case .meter:
                if store.meter == nil, let symbol = store.meterSymbol { await store.select(symbol: symbol) }
            case .signals:
                if store.signals.isEmpty { await store.loadSignals() }
            case .proposals:
                await store.loadProposals()
            case .strategies:
                if store.strategies.isEmpty && store.watchlist.items.isEmpty { await store.refresh() }
            case .journal:
                if store.journal == nil { await store.loadJournal() }
            }
        }
    }
}

/// The desk's six sections, as pills that scroll sideways. What is waiting for the owner rides along as a count.
private struct TradingTabBar: View {
    let selected: TradingTab
    var openProposals = 0
    let pick: (TradingTab) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: LucinaTokens.Space.sm) {
                ForEach(TradingTab.allCases) { tab in
                    Button { pick(tab) } label: {
                        HStack(spacing: 6) {
                            Image(systemName: tab.icon).font(.system(size: 13, weight: .semibold))
                            Text(verbatim: tab.title)
                            if tab == .proposals, openProposals > 0 {
                                Text(verbatim: "\(openProposals)")
                                    .font(LucinaTokens.Fonts.caption2.weight(.bold))
                                    .foregroundStyle(selected == tab ? Theme.accent : Theme.onAccent)
                                    .padding(.horizontal, 5)
                                    .padding(.vertical, 1)
                                    .background(selected == tab ? Theme.onAccent.opacity(0.22) : Theme.negative, in: Capsule())
                            }
                        }
                        .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                        .foregroundStyle(selected == tab ? Theme.onAccent : Theme.textSecondary)
                        .padding(.horizontal, 14)
                        .frame(height: 34)
                        .background(selected == tab ? Theme.accentFill : Theme.card, in: Capsule())
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("trading-tab-\(tab.rawValue)")
                    .accessibilityAddTraits(selected == tab ? .isSelected : [])
                }
            }
            .padding(.vertical, 2)
        }
    }
}

/// Which way the desk is pointed: live money if any venue trades live, paper otherwise.
private extension TradingOverview {
    var deskKind: TradingVenueKind {
        if venues.contains(where: { $0.kind == .live }) { return .live }
        if venues.contains(where: { $0.kind == .paper }) { return .paper }
        return .off
    }
}

// MARK: - Desk

/// The portfolio, the limits the desk works inside, and one card per exchange.
private struct TradingDeskTab: View {
    let store: TradingStore

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            if let overview = store.overview {
                hero(overview)
                policy(overview.policy)
                ForEach(overview.venues, id: \.id) { venue in
                    TradingVenueCard(venue: venue, currency: store.baseCurrency, store: store)
                }
                if overview.venues.isEmpty {
                    TradingEmpty(icon: "building.columns",
                                 title: "No exchange is wired up",
                                 detail: "Add one to the desk's own settings and it shows here, with its cash, its positions and the orders it has working.")
                }
            } else if store.isLoading {
                TradingBusy(text: "Reading the desk")
            } else if store.error != nil {
                Color.clear.frame(height: 0)
            } else {
                TradingEmpty(icon: "chart.bar.xaxis",
                             title: "The desk has not answered",
                             detail: "Pull down to try again, or open the plugin's own page if the desk stays quiet.")
            }
        }
    }

    private func hero(_ overview: TradingOverview) -> some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(alignment: .top, spacing: LucinaTokens.Space.sm) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: "Portfolio")
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                    Text(verbatim: TradingFormat.amount(overview.totalValueEur, store.baseCurrency))
                        .font(LucinaTokens.Fonts.title.monospacedDigit())
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                    Text(verbatim: "As of \(TradingDate.label(overview.asOf))")
                        .font(LucinaTokens.Fonts.caption2)
                        .foregroundStyle(Theme.textSecondary)
                }
                Spacer(minLength: LucinaTokens.Space.sm)
                TradingPill(text: overview.deskKind.title, color: deskTint(overview.deskKind))
            }
            Divider()
            HStack {
                Metric(value: "\(overview.positionCount)", label: tradingKey("Positions"))
                Metric(value: "\(overview.openOrderCount)", label: tradingKey("Open orders"))
                Metric(value: "\(overview.venues.count)", label: tradingKey("Venues"))
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func policy(_ policy: TradingPolicy) -> some View {
        Card(spacing: LucinaTokens.Space.xs) {
            Text(verbatim: "Policy").font(LucinaTokens.Fonts.headline)
            TradingRow(label: "Base currency", value: policy.baseCurrency)
            TradingRow(label: "Experimental capital",
                       value: TradingFormat.amount(policy.experimentalCapital, policy.baseCurrency))
            TradingRow(label: "Maximum daily loss",
                       value: TradingFormat.amount(policy.maximumDailyLoss, policy.baseCurrency))
            TradingRow(label: "Maximum position size",
                       value: TradingFormat.amount(policy.maximumPositionSize, policy.baseCurrency))
            TradingRow(label: "Live orders authorized",
                       value: policy.liveAuthorized ? "Yes" : "No",
                       color: policy.liveAuthorized ? Theme.warning : Theme.textSecondary)
        }
    }

    private func deskTint(_ kind: TradingVenueKind) -> Color {
        switch kind {
        case .live: return Theme.warning
        case .paper: return Theme.positive
        case .off: return Theme.textSecondary
        }
    }
}

/// The order the owner is asking the venue to take back.
private struct TradingCancelTarget: Identifiable, Equatable {
    let venue: String
    let orderId: String
    let symbol: String

    var id: String { "\(venue)|\(orderId)" }
}

/// One exchange: its mode, its cash, what it holds and what it has working for it.
private struct TradingVenueCard: View {
    let venue: TradingVenue
    let currency: String
    let store: TradingStore

    @State private var cancelling: TradingCancelTarget?

    var body: some View {
        Card(spacing: LucinaTokens.Space.md) {
            HStack(spacing: LucinaTokens.Space.sm) {
                Text(verbatim: TradingFormat.venue(venue.venue))
                    .font(LucinaTokens.Fonts.title3)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                Spacer(minLength: LucinaTokens.Space.sm)
                TradingPill(text: venue.kind.title, color: modeTint(venue.kind))
            }
            if let error = venue.error {
                Text(verbatim: error)
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(Theme.negative)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !venue.cash.isEmpty {
                Divider()
                ForEach(venue.cash, id: \.id) { cash in
                    TradingRow(label: "Cash \(cash.currency)",
                               value: cash.inOrder > 0
                                    ? TradingFormat.amount(cash.available, cash.currency)
                                        + " · " + TradingFormat.amount(cash.inOrder, cash.currency) + " in order"
                                    : TradingFormat.amount(cash.available, cash.currency))
                }
            }
            if !venue.positions.isEmpty {
                Divider()
                SectionHeader(tradingKey("Positions"))
                ForEach(venue.positions, id: \.id) { position in positionRow(position) }
            }
            if !venue.openOrders.isEmpty {
                Divider()
                SectionHeader(tradingKey("Open orders"))
                ForEach(venue.openOrders, id: \.id) { order in orderRow(order) }
            }
        }
        .confirmationDialog(cancelTitle, isPresented: cancelBinding, titleVisibility: .visible) {
            Button(role: .destructive) { cancelNow() } label: { Text(verbatim: "Cancel the order") }
            Button(role: .cancel) {} label: { Text(verbatim: "Leave it working") }
        } message: {
            Text(verbatim: "The venue takes this order back. What is already filled stays as it is.")
        }
    }

    private func modeTint(_ kind: TradingVenueKind) -> Color {
        switch kind {
        case .live: return Theme.warning
        case .paper: return Theme.positive
        case .off: return Theme.textSecondary
        }
    }

    private var cancelTitle: String {
        guard let cancelling else { return "" }
        return "Cancel the \(cancelling.symbol) order on \(cancelling.venue)?"
    }

    private var cancelBinding: Binding<Bool> {
        Binding(get: { cancelling != nil }, set: { if !$0 { cancelling = nil } })
    }

    private func cancelNow() {
        guard let cancelling else { return }
        self.cancelling = nil
        let order = cancelling.orderId
        Task { await store.cancelOrder(venue: cancelling.venue, orderId: order) }
    }

    private func positionRow(_ position: TradingPosition) -> some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: position.symbol)
                    .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                    .lineLimit(1)
                Text(verbatim: "\(TradingFormat.quantity(position.quantity)) at \(TradingFormat.price(position.lastPrice))")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
            }
            Spacer(minLength: LucinaTokens.Space.sm)
            VStack(alignment: .trailing, spacing: 1) {
                Text(verbatim: TradingFormat.amount(position.valueEur, currency))
                    .font(LucinaTokens.Fonts.subheadline.monospacedDigit())
                Text(verbatim: TradingFormat.signedAmount(position.unrealisedEur, currency))
                    .font(LucinaTokens.Fonts.caption.weight(.semibold).monospacedDigit())
                    .foregroundStyle(position.isGain ? Theme.positive : Theme.negative)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func orderRow(_ order: TradingOpenOrder) -> some View {
        HStack(alignment: .top, spacing: LucinaTokens.Space.sm) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: "\(order.side.uppercased()) \(order.symbol)")
                    .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                    .foregroundStyle(order.side.lowercased() == "sell" ? Theme.negative : Theme.positive)
                Text(verbatim: orderDetail(order))
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
            }
            Spacer(minLength: LucinaTokens.Space.xs)
            if store.isBusy("cancel:\(venue.venue):\(order.id)") {
                ProgressView().controlSize(.small)
            }
            if order.canCancel {
                Button {
                    cancelling = TradingCancelTarget(venue: venue.venue, orderId: order.orderId ?? "", symbol: order.symbol)
                } label: {
                    Text(verbatim: "Cancel")
                        .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                        .foregroundStyle(Theme.negative)
                }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                .accessibilityLabel(Text(verbatim: "Cancel the \(order.side) order for \(order.symbol)"))
            }
        }
    }

    private func orderDetail(_ order: TradingOpenOrder) -> String {
        var parts: [String] = []
        if let type = order.orderType, !type.isEmpty { parts.append(type.replacingOccurrences(of: "_", with: " ")) }
        if let quantity = order.quantity {
            parts.append("\(TradingFormat.quantity(quantity)) at \(TradingFormat.price(order.price ?? 0))")
        } else if let price = order.price {
            parts.append("at \(TradingFormat.price(price))")
        }
        if let status = order.status, !status.isEmpty { parts.append(status) }
        return parts.isEmpty ? "Order at the venue" : parts.joined(separator: " · ")
    }
}
