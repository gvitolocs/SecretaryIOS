import Foundation
import Observation
import SwiftUI

// Four of the desk's six sections: the meter for one symbol, the signals the strategies are giving, the
// proposals waiting on the owner, the watchlist with its registry, and the journal. The sheets that write to
// them — a new order, a symbol, an approval — are in TradingSheets.swift.

/// Titles given to controls that take a `String` instead of a key: a file constant stays out of the views'
/// initializers, and a `String` title is neither translated nor collected into Localizable.xcstrings.
private let tradingMeterSymbolTitle = "Meter symbol"
private let tradingProposalFilterTitle = "Proposals"
private let tradingJournalSectionTitle = "Journal section"

// MARK: - Meter

/// What the desk's own reading of one symbol looks like: a half dial, the parts that moved it, the votes.
struct TradingMeterTab: View {
    let store: TradingStore

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            if !store.watchSymbols.isEmpty {
                Card(spacing: LucinaTokens.Space.xxs) {
                    Picker(tradingMeterSymbolTitle, selection: symbolBinding) {
                        ForEach(store.watchSymbols, id: \.self) { symbol in
                            Text(verbatim: symbol).tag(symbol)
                        }
                    }
                    .pickerStyle(.menu)
                }
            }
            if let meter = store.meter {
                reading(meter)
                ForEach(Array(meter.components.enumerated()), id: \.offset) { _, component in
                    TradingMeterComponentCard(component: component)
                }
                disclaimer(meter)
            } else if store.isLoading {
                TradingBusy(text: "Reading the meter")
            } else if store.watchSymbols.isEmpty {
                TradingEmpty(icon: "gauge.with.dots.needle.50percent",
                             title: "Nothing to read yet",
                             detail: "Add a symbol on the Watchlist tab. The meter scores a symbol the desk follows, out of its own candles.")
            } else {
                TradingEmpty(icon: "gauge.with.dots.needle.50percent",
                             title: "No reading for this symbol",
                             detail: "Pull down to ask the desk again: it scores a symbol only once it has candles for it.")
            }
        }
    }

    /// Picking a symbol is the meter's own read, so the answer comes back for that symbol alone.
    private var symbolBinding: Binding<String> {
        Binding(get: { store.meterSymbol ?? "" },
                set: { symbol in
                    guard !symbol.isEmpty else { return }
                    Task { await store.select(symbol: symbol) }
                })
    }

    private func reading(_ meter: TradingMeter) -> some View {
        let score = meter.needle
        let label = TradingFormat.text(meter.label, TradingFormat.verdict(score))
        return Card(spacing: LucinaTokens.Space.md) {
            TradingGauge(score: score)
                .frame(maxWidth: 260)
                .frame(height: 132)
                .frame(maxWidth: .infinity)
            VStack(spacing: 2) {
                Text(verbatim: label)
                    .font(LucinaTokens.Fonts.title3)
                    .foregroundStyle(tradingVerdictColor(score))
                HStack(spacing: LucinaTokens.Space.md) {
                    Text(verbatim: TradingFormat.score(score))
                        .font(LucinaTokens.Fonts.title2.monospacedDigit())
                    if let confidence = meter.confidence {
                        Text(verbatim: "Confidence \(TradingFormat.percent(confidence))")
                            .font(LucinaTokens.Fonts.subheadline)
                            .foregroundStyle(Theme.textSecondary)
                    }
                }
            }
            .frame(maxWidth: .infinity)
            Text(verbatim: context(meter))
                .font(LucinaTokens.Fonts.caption)
                .foregroundStyle(Theme.textSecondary)
                .frame(maxWidth: .infinity)
        }
        .accessibilityElement(children: .combine)
    }

    private func context(_ meter: TradingMeter) -> String {
        var parts = ["As of \(TradingDate.label(meter.asOf))"]
        if let close = meter.close { parts.append("Close \(TradingFormat.price(close))") }
        if let bars = meter.barsAvailable { parts.append("\(bars) bars") }
        return parts.joined(separator: " · ")
    }

    private func disclaimer(_ meter: TradingMeter) -> some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
            HStack(spacing: 6) {
                Image(systemName: "exclamationmark.triangle").foregroundStyle(Theme.warning)
                Text(verbatim: "Not investment advice")
                    .font(LucinaTokens.Fonts.caption.weight(.semibold))
                    .foregroundStyle(Theme.warning)
            }
            Text(verbatim: TradingFormat.text(meter.disclaimer, TradingDisclaimer.text))
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, LucinaTokens.Space.xs)
    }
}

/// The sentence every reading is shown with, for the desk that sent no words of its own.
enum TradingDisclaimer {
    static let text = "The meter is Lucina's own arithmetic on her candles: a description of what the prices "
        + "have been doing, not a promise about what they will do. Nothing here is investment advice, and every "
        + "order still passes the desk's risk gate before it reaches an exchange."
}

/// The five bands of the dial, from a strong sell on the left to a strong buy on the right.
enum TradingGaugeBand {
    static let all: [(title: String, color: Color)] = [
        ("Strong sell", Theme.negative),
        ("Sell", Theme.negative.opacity(0.5)),
        ("Hold", Theme.textTertiary),
        ("Buy", Theme.positive.opacity(0.5)),
        ("Strong buy", Theme.positive),
    ]

    /// -1 lies on the left end of the semicircle and +1 on the right: 180° sweeps over the top to 360°.
    static func degrees(for score: Double) -> Double {
        180 + (min(1, max(-1, score)) + 1) / 2 * 180
    }
}

/// The meter as it is meant to be read: five coloured bands on a half dial and a needle that moves to the score.
struct TradingGauge: View {
    let score: Double

    var body: some View {
        GeometryReader { geo in
            let centre = CGPoint(x: geo.size.width / 2, y: geo.size.height)
            let stroke: CGFloat = 16
            let radius = max(20, min(geo.size.width / 2, geo.size.height) - stroke / 2)
            ZStack(alignment: .bottom) {
                Canvas { context, _ in
                    let span = 180 / Double(TradingGaugeBand.all.count)
                    for (index, band) in TradingGaugeBand.all.enumerated() {
                        var arc = Path()
                        arc.addArc(center: centre, radius: radius,
                                   startAngle: .degrees(180 + Double(index) * span),
                                   endAngle: .degrees(180 + Double(index + 1) * span),
                                   clockwise: false)
                        context.stroke(arc, with: .color(band.color),
                                       style: StrokeStyle(lineWidth: stroke, lineCap: .butt))
                    }
                }
                needle(radius: radius)
            }
        }
        .accessibilityLabel(Text(verbatim: "Meter at \(TradingFormat.score(score)): \(TradingFormat.verdict(score))"))
    }

    private func needle(radius: CGFloat) -> some View {
        ZStack(alignment: .bottom) {
            Capsule()
                .fill(Theme.text)
                .frame(width: 4, height: max(12, radius - 16))
            Circle()
                .fill(Theme.text)
                .frame(width: 14, height: 14)
        }
        .frame(maxWidth: .infinity, alignment: .bottom)
        // The needle points straight up at rest, and straight up on the dial is 270°.
        .rotationEffect(.degrees(TradingGaugeBand.degrees(for: score) - 270), anchor: .bottom)
        .animation(.easeInOut(duration: LucinaTokens.Motion.slow), value: score)
    }
}

/// One part of the score: how far it pulls, and which indicators said so.
struct TradingMeterComponentCard: View {
    let component: TradingMeterComponent

    var body: some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(alignment: .firstTextBaseline, spacing: LucinaTokens.Space.sm) {
                Text(verbatim: TradingFormat.text(component.name, "Component"))
                    .font(LucinaTokens.Fonts.headline)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                Spacer(minLength: LucinaTokens.Space.sm)
                if let score = component.score {
                    Text(verbatim: TradingFormat.score(score, signed: true))
                        .font(LucinaTokens.Fonts.subheadline.monospacedDigit())
                        .foregroundStyle(tradingVerdictColor(score))
                }
            }
            TradingDivergingBar(score: component.score ?? 0).frame(height: 10)
            HStack(alignment: .top) {
                if let weight = component.weight {
                    Text(verbatim: "Weight \(TradingFormat.percent(weight))")
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                }
                Spacer(minLength: LucinaTokens.Space.sm)
                if !component.groups.isEmpty {
                    Text(verbatim: component.groups.compactMap(groupText).joined(separator: " · "))
                        .font(LucinaTokens.Fonts.caption2)
                        .foregroundStyle(Theme.textTertiary)
                        .multilineTextAlignment(.trailing)
                }
            }
            if !component.votes.isEmpty {
                DisclosureGroup {
                    VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) {
                        ForEach(Array(component.votes.enumerated()), id: \.offset) { at, vote in
                            voteRow(vote)
                            if at < component.votes.count - 1 { Divider() }
                        }
                    }
                    .padding(.top, LucinaTokens.Space.xs)
                } label: {
                    Text(verbatim: "\(component.votes.count) votes")
                        .font(LucinaTokens.Fonts.subheadline)
                        .foregroundStyle(Theme.accent)
                }
            }
        }
    }

    private func groupText(_ group: TradingMeterGroup) -> String? {
        guard !group.name.isEmpty else { return nil }
        if let score = group.score { return "\(group.name) \(TradingFormat.score(score))" }
        return group.name
    }

    private func voteRow(_ vote: TradingMeterVote) -> some View {
        HStack(alignment: .top, spacing: LucinaTokens.Space.sm) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: TradingFormat.text(vote.indicator, "Indicator"))
                    .font(LucinaTokens.Fonts.subheadline)
                if let value = vote.value {
                    Text(verbatim: TradingFormat.quantity(value))
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                }
                Text(verbatim: voteLine(vote))
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: LucinaTokens.Space.sm)
            TradingPill(text: voteText(vote.vote), color: voteColor(vote.vote))
        }
        .accessibilityElement(children: .combine)
    }

    private func voteLine(_ vote: TradingMeterVote) -> String {
        if vote.withheld { return "Withheld: the desk did not have enough of this indicator to count it." }
        return TradingFormat.text(vote.reason, "No reason given.")
    }

    private func voteText(_ vote: Double?) -> String {
        guard let vote else { return "None" }
        if vote > 0.05 { return "Buy" }
        if vote < -0.05 { return "Sell" }
        return "None"
    }

    private func voteColor(_ vote: Double?) -> Color {
        guard let vote else { return Theme.textSecondary }
        if vote > 0.05 { return Theme.positive }
        if vote < -0.05 { return Theme.negative }
        return Theme.textSecondary
    }
}

/// A score that reads outwards from the middle: right for a buy, left for a sell.
struct TradingDivergingBar: View {
    let score: Double

    var body: some View {
        let clamped = min(1, max(-1, score))
        GeometryReader { geo in
            let half = max(1, geo.size.width / 2)
            let length = max(3, half * abs(clamped))
            ZStack(alignment: clamped < 0 ? .trailing : .leading) {
                Capsule().fill(Theme.field)
                Capsule()
                    .fill(clamped >= 0 ? Theme.positive : Theme.negative)
                    .frame(width: length)
                    .offset(x: clamped < 0 ? -half : half)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .overlay(Rectangle().fill(Theme.separator).frame(width: 1))
        .accessibilityHidden(true)
    }
}

// MARK: - Signals

/// What every strategy says about every symbol the desk follows.
struct TradingSignalsTab: View {
    let store: TradingStore

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            if store.signals.isEmpty {
                if store.isLoading {
                    TradingBusy(text: "Asking the strategies")
                } else {
                    TradingEmpty(icon: "antenna.radiowaves.left.and.right",
                                 title: "No signals",
                                 detail: "The desk answers with one row per symbol it follows. Add a symbol on the Watchlist tab, then pull down.")
                }
            } else {
                ForEach(store.signals, id: \.id) { item in
                    TradingSignalCard(item: item, currency: store.baseCurrency)
                }
            }
        }
    }
}

/// One symbol: the meter's reading of it, what each strategy wants, and what the desk is holding.
struct TradingSignalCard: View {
    let item: TradingSignalItem
    let currency: String

    var body: some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(spacing: LucinaTokens.Space.sm) {
                Text(verbatim: item.symbol)
                    .font(LucinaTokens.Fonts.title3)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                if !item.venue.isEmpty { TradingPill(text: TradingFormat.venue(item.venue), color: Theme.textSecondary) }
                Spacer(minLength: LucinaTokens.Space.xs)
                if let meter = item.meter {
                    TradingPill(text: "\(meter.label) \(TradingFormat.score(meter.score)) · "
                                    + TradingFormat.percent(meter.confidence),
                                color: tradingVerdictColor(meter.score))
                }
            }
            if !item.strategies.isEmpty {
                Divider()
                VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) {
                    ForEach(Array(item.strategies.enumerated()), id: \.offset) { _, signal in
                        HStack(spacing: LucinaTokens.Space.sm) {
                            Text(verbatim: TradingFormat.text(signal.id, "strategy"))
                                .font(LucinaTokens.Fonts.subheadline)
                                .lineLimit(1)
                            TradingPill(text: signal.kind.title, color: signalTint(signal.kind))
                            Spacer(minLength: LucinaTokens.Space.xs)
                            if !signal.edgeVerdict.isEmpty {
                                TradingPill(text: signal.edgeVerdict, color: Theme.accent)
                            }
                        }
                        .accessibilityElement(children: .combine)
                    }
                }
            }
            if let holding = item.holding {
                Divider()
                VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                    TradingRow(label: "Holding",
                               value: holding.entryPrice > 0
                                    ? "\(TradingFormat.quantity(holding.quantity)) at \(TradingFormat.price(holding.entryPrice))"
                                    : TradingFormat.quantity(holding.quantity))
                    if let check = holding.holdCheck {
                        HStack(spacing: LucinaTokens.Space.sm) {
                            TradingPill(text: TradingFormat.holdAction(check.action),
                                        color: tradingActionColor(check.action))
                            if let stop = check.stop, stop > 0 {
                                Text(verbatim: "Stop \(TradingFormat.price(stop))")
                                    .font(LucinaTokens.Fonts.caption)
                                    .foregroundStyle(Theme.textSecondary)
                            }
                            Spacer(minLength: 0)
                        }
                        if let rationale = check.rationale, !rationale.isEmpty {
                            Text(verbatim: rationale)
                                .font(LucinaTokens.Fonts.footnote)
                                .foregroundStyle(Theme.textSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
            }
        }
    }

    private func signalTint(_ kind: TradingSignalKind) -> Color {
        switch kind {
        case .enter: return Theme.positive
        case .exit: return Theme.negative
        case .hold: return Theme.textSecondary
        }
    }
}

// MARK: - Proposals

/// The tray: what the desk wants to do, and the two answers the owner can give it.
struct TradingProposalsTab: View {
    let store: TradingStore
    let onNewOrder: () -> Void

    @State private var protectiveStop = false

    var body: some View {
        @Bindable var store = store
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            HStack(spacing: LucinaTokens.Space.sm) {
                Button {
                    Task { await store.askLucina(withProtectiveStop: protectiveStop) }
                } label: {
                    if store.isBusy("refresh") {
                        ProgressView().tint(Theme.onAccent)
                    } else {
                        Label { Text(verbatim: "Ask Lucina") } icon: { Image(systemName: "sparkles") }
                    }
                }
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .disabled(store.isBusy("refresh"))
                .accessibilityIdentifier("trading-ask-lucina")
                Button {
                    onNewOrder()
                } label: {
                    Label { Text(verbatim: "New Order") } icon: { Image(systemName: "plus") }
                }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                .accessibilityIdentifier("trading-new-order-button")
            }
            Toggle(isOn: $protectiveStop) {
                Text(verbatim: "Ask for a protective stop with every proposal")
            }
            .font(LucinaTokens.Fonts.footnote)
            Picker(tradingProposalFilterTitle, selection: $store.proposalFilter) {
                ForEach(TradingProposalFilter.allCases) { filter in
                    Text(verbatim: filter.title).tag(filter)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            if store.proposals.isEmpty {
                if store.isLoading {
                    TradingBusy(text: "Reading the tray")
                } else {
                    TradingEmpty(icon: "tray",
                                 title: store.proposalFilter == .open ? "Nothing is waiting" : "No proposals yet",
                                 detail: "Ask Lucina and the desk looks again: what it would place now, and what its risk gate says about it.")
                }
            } else {
                ForEach(store.proposals) { proposal in
                    TradingProposalCard(proposal: proposal, currency: store.baseCurrency, store: store)
                }
            }
        }
        .onChange(of: store.proposalFilter) { _, _ in
            Task { await store.loadProposals() }
        }
    }
}

/// One order the desk wants placed, with the gate's own answer next to it.
struct TradingProposalCard: View {
    let proposal: TradingProposal
    let currency: String
    let store: TradingStore

    var body: some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(spacing: LucinaTokens.Space.sm) {
                TradingPill(text: proposal.side.uppercased(), color: proposal.isBuy ? Theme.positive : Theme.negative)
                Text(verbatim: proposal.symbol)
                    .font(LucinaTokens.Fonts.title3)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                Spacer(minLength: LucinaTokens.Space.xs)
                if !proposal.venue.isEmpty { TradingPill(text: TradingFormat.venue(proposal.venue), color: Theme.textSecondary) }
                if proposal.isDecided, !proposal.status.isEmpty {
                    TradingPill(text: proposal.status, color: Theme.textSecondary)
                }
            }
            Text(verbatim: detail)
                .font(LucinaTokens.Fonts.subheadline)
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
            if let meter = proposal.meter {
                HStack(spacing: LucinaTokens.Space.sm) {
                    TradingPill(text: "Meter \(meter.label) \(TradingFormat.score(meter.score))",
                                color: tradingVerdictColor(meter.score))
                    if !proposal.strategies.isEmpty {
                        Text(verbatim: proposal.strategies.joined(separator: ", "))
                            .font(LucinaTokens.Fonts.caption)
                            .foregroundStyle(Theme.textSecondary)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 0)
                }
            }
            if let risk = proposal.risk {
                Divider()
                HStack(spacing: LucinaTokens.Space.sm) {
                    Text(verbatim: "Risk gate")
                        .font(LucinaTokens.Fonts.caption)
                        .foregroundStyle(Theme.textSecondary)
                    TradingPill(text: risk.title, color: riskColor(risk))
                    Spacer(minLength: 0)
                }
                ForEach(Array(risk.reasons.enumerated()), id: \.offset) { _, reason in
                    Text(verbatim: "· \(reason)")
                        .font(LucinaTokens.Fonts.footnote)
                        .foregroundStyle(risk.isBlocked ? Theme.negative : Theme.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if !proposal.rationale.isEmpty {
                DisclosureGroup {
                    VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                        ForEach(Array(proposal.rationale.enumerated()), id: \.offset) { _, line in
                            Text(verbatim: line)
                                .font(LucinaTokens.Fonts.footnote)
                                .foregroundStyle(Theme.textSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .padding(.top, LucinaTokens.Space.xxs)
                } label: {
                    Text(verbatim: "Why the desk wants this")
                        .font(LucinaTokens.Fonts.subheadline)
                        .foregroundStyle(Theme.accent)
                }
            }
            if let order = proposal.order {
                Text(verbatim: orderLine(order))
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(orderColor(order))
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let error = proposal.error, !error.isEmpty {
                Text(verbatim: error)
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(Theme.negative)
                    .fixedSize(horizontal: false, vertical: true)
            }
            // A decided proposal or one with no expiry has no countdown to tick.
            if !proposal.isDecided, let expiry = proposal.expiresAtDate {
                TimelineView(.periodic(from: .now, by: 1)) { context in
                    Text(verbatim: TradingFormat.countdown(to: expiry, now: context.date))
                        .font(LucinaTokens.Fonts.caption.monospacedDigit())
                        .foregroundStyle(expiry <= context.date ? Theme.negative : Theme.textSecondary)
                }
            }
            actions
        }
    }

    @ViewBuilder private var actions: some View {
        if proposal.canApprove {
            HStack(spacing: LucinaTokens.Space.sm) {
                Button {
                    Task { _ = await store.approve(proposal) }
                } label: {
                    if store.isBusy("approve:\(proposal.id)") {
                        ProgressView().tint(Theme.onAccent)
                    } else {
                        Text(verbatim: "Approve")
                    }
                }
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .accessibilityIdentifier("trading-approve-\(proposal.id)")
                Button {
                    Task { await store.reject(proposal) }
                } label: {
                    if store.isBusy("reject:\(proposal.id)") {
                        ProgressView()
                    } else {
                        Text(verbatim: "Reject")
                    }
                }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                Spacer(minLength: 0)
            }
        } else if !proposal.isDecided {
            Text(verbatim: proposal.isRiskBlocked
                    ? "The risk gate will not let this order through."
                    : "This proposal ran out of time before it was answered.")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var detail: String {
        var parts: [String] = []
        parts.append(proposal.orderType.isEmpty ? "order" : proposal.orderType.replacingOccurrences(of: "_", with: " "))
        if let quantity = proposal.quantity { parts.append("\(TradingFormat.quantity(quantity)) \(proposal.symbol)") }
        if let amount = proposal.amountQuote { parts.append("for \(TradingFormat.amount(amount, currency))") }
        if let value = proposal.estimatedValueEur { parts.append("≈ \(TradingFormat.amount(value, currency))") }
        if let limit = proposal.limitPrice { parts.append("limit \(TradingFormat.price(limit))") }
        if let stop = proposal.stopPrice { parts.append("stop \(TradingFormat.price(stop))") }
        return parts.joined(separator: " · ")
    }

    private func riskColor(_ risk: TradingRisk) -> Color {
        if risk.isBlocked { return Theme.negative }
        return risk.title == "Allowed" ? Theme.positive : Theme.warning
    }

    private func orderColor(_ order: TradingOrderStatus) -> Color {
        if order.isPlaced { return Theme.positive }
        if order.isFailed { return Theme.negative }
        return Theme.textSecondary
    }

    private func orderLine(_ order: TradingOrderStatus) -> String {
        if order.isUnknown { return "The desk does not know yet whether the exchange took this order." }
        if order.isFailed { return order.error ?? "The venue refused the order (\(order.status ?? "no status"))." }
        let id = order.orderId ?? order.symbol ?? "order"
        return "Order \(id): \(order.status ?? "at the venue")"
    }
}

// MARK: - Watchlist and strategies

/// What the desk follows, and which of her strategies follow each symbol.
struct TradingStrategiesTab: View {
    let store: TradingStore
    let onAddSymbol: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            SectionHeader(tradingKey("Watchlist")) {
                Button { onAddSymbol() } label: {
                    Text(verbatim: "Add Symbol")
                        .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                }
                .accessibilityIdentifier("trading-add-symbol")
            }
            if store.draftWatch.isEmpty {
                TradingEmpty(icon: "star",
                             title: "The watchlist is empty",
                             detail: "Add a symbol and pick the strategies that follow it. The meter, the signals and the proposals all read from this list.")
            } else {
                ForEach(store.draftWatch, id: \.id) { item in watchCard(item) }
            }
            if store.watchChanges {
                HStack(spacing: LucinaTokens.Space.sm) {
                    Button {
                        Task { _ = await store.saveWatchlist() }
                    } label: {
                        if store.isBusy("save") { ProgressView().tint(Theme.onAccent) } else { Text(verbatim: "Save Changes") }
                    }
                    .buttonStyle(.borderedProminent)
                    .buttonBorderShape(.capsule)
                    .accessibilityIdentifier("trading-save-watchlist")
                    Button {
                        store.resetWatchlist()
                    } label: {
                        Text(verbatim: "Discard")
                    }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    Spacer(minLength: 0)
                }
                Text(verbatim: "Nothing is sent until you save. The desk starts following what is on the list at its next look.")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            SectionHeader(tradingKey("Strategy registry"))
            if store.strategies.isEmpty {
                TradingEmpty(icon: "square.stack.3d.up",
                             title: "No strategies registered",
                             detail: "The desk answers with its registry once it is configured. Pull down to ask it again.")
            } else {
                ForEach(store.strategies) { strategy in registryCard(strategy) }
            }
        }
    }

    private func watchCard(_ item: TradingWatchItem) -> some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(spacing: LucinaTokens.Space.sm) {
                Text(verbatim: item.symbol)
                    .font(LucinaTokens.Fonts.title3)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                if !item.venue.isEmpty { TradingPill(text: TradingFormat.venue(item.venue), color: Theme.textSecondary) }
                Spacer(minLength: LucinaTokens.Space.xs)
                Button {
                    store.removeWatch(item)
                } label: {
                    Text(verbatim: "Remove")
                        .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                        .foregroundStyle(Theme.negative)
                }
                .accessibilityLabel(Text(verbatim: "Remove \(item.symbol) from the watchlist"))
            }
            if !store.strategies.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: LucinaTokens.Space.xs) {
                        ForEach(store.strategies) { strategy in
                            ChipButton(title: tradingKey(strategy.name),
                                       icon: store.hasStrategy(strategy.id, on: item) ? "checkmark" : nil,
                                       isOn: store.hasStrategy(strategy.id, on: item)) {
                                store.setStrategy(strategy.id, on: item.symbol, venue: item.venue)
                            }
                        }
                    }
                    .padding(.vertical, 2)
                }
            }
            Text(verbatim: item.strategies.isEmpty
                    ? "Nothing follows this symbol yet. Tap a strategy to assign it."
                    : "Followed by \(item.strategies.count) of \(store.strategies.count) strategies.")
                .font(LucinaTokens.Fonts.caption)
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func registryCard(_ strategy: TradingStrategy) -> some View {
        Card(spacing: LucinaTokens.Space.sm) {
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: TradingFormat.text(strategy.name, strategy.id))
                    .font(LucinaTokens.Fonts.headline)
                if !strategy.detail.isEmpty {
                    Text(verbatim: strategy.detail)
                        .font(LucinaTokens.Fonts.footnote)
                        .foregroundStyle(Theme.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if store.draftWatch.isEmpty {
                Text(verbatim: "Nothing on the watchlist to assign it to.")
                    .font(LucinaTokens.Fonts.caption)
                    .foregroundStyle(Theme.textSecondary)
            } else {
                Divider()
                ForEach(store.draftWatch, id: \.id) { item in
                    Toggle(isOn: Binding(get: { store.hasStrategy(strategy.id, on: item) },
                                         set: { _ in store.setStrategy(strategy.id, on: item.symbol, venue: item.venue) })) {
                        Text(verbatim: item.venue.isEmpty ? item.symbol : "\(item.symbol) · \(TradingFormat.venue(item.venue))")
                            .font(LucinaTokens.Fonts.subheadline)
                    }
                }
            }
        }
    }
}

// MARK: - Journal

/// What the desk did: its orders, its fills and the decisions it wrote down.
struct TradingJournalTab: View {
    let store: TradingStore

    var body: some View {
        @Bindable var store = store
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            Picker(tradingJournalSectionTitle, selection: $store.journalSection) {
                ForEach(TradingJournalSection.allCases) { section in
                    Text(verbatim: section.title).tag(section)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            if store.journal == nil {
                if store.isLoading {
                    TradingBusy(text: "Reading the journal")
                } else {
                    TradingEmpty(icon: "book",
                                 title: "The journal is empty",
                                 detail: "Orders, fills and decisions are written here as the desk works. Pull down to read it.")
                }
            } else {
                let rows = rowsFor(store.journalSection)
                if rows.isEmpty {
                    TradingEmpty(icon: store.journalSection.icon,
                                 title: "Nothing under \(store.journalSection.title.lowercased())",
                                 detail: "The desk wrote no rows of this kind. The other two lists may still have something.")
                } else {
                    ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                        TradingJournalRowCard(row: row)
                    }
                }
            }
        }
    }

    private func rowsFor(_ section: TradingJournalSection) -> [TradingJournalRow] {
        switch section {
        case .orders: return store.journal?.orders ?? []
        case .fills: return store.journal?.fills ?? []
        case .decisions: return store.journal?.decisions ?? []
        }
    }
}

/// One journal row. The plugin never promised a shape for these, so whatever came is shown, in the order the
/// fields are worth reading.
struct TradingJournalRowCard: View {
    let row: TradingJournalRow

    var body: some View {
        Card(spacing: LucinaTokens.Space.xs) {
            if !row.title.isEmpty {
                Text(verbatim: row.title).font(LucinaTokens.Fonts.headline)
            }
            ForEach(Array(row.lines.enumerated()), id: \.offset) { _, line in
                TradingRow(label: line.key, value: line.text)
            }
            if row.lines.isEmpty {
                Text(verbatim: "A row with nothing in it").font(LucinaTokens.Fonts.caption)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
