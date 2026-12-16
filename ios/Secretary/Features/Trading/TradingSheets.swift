import Foundation
import Observation
import SwiftUI

// The three sheets the desk writes from: an order the owner is asking the desk to place, a symbol added to the
// watchlist, and the code that turns an approved proposal into an order at the exchange. Everything here is
// native — the approval's own countdown, its summary and its six digits included — and every English label is
// `Text(verbatim:)`, so none of it becomes a Localizable.xcstrings key.

/// Titles for controls that take a `String` rather than a key. File constants, so they stay out of the sheets'
/// initializers and out of the string catalog.
private let tradingVenueTitle = "Venue"
private let tradingSideTitle = "Side"
private let tradingOrderTypeTitle = "Order type"
private let tradingSizeTitle = "Sized by"
private let tradingStrategyTitle = "Strategies that follow it"

/// Which side of a position the owner is asking for.
private enum TradingSheetSide: String, CaseIterable, Identifiable {
    case buy, sell

    var id: String { rawValue }
    var title: String { self == .buy ? "Buy" : "Sell" }
}

/// The four order types the desk takes. `rawValue` is what the plugin's own form sends.
private enum TradingSheetOrderType: String, CaseIterable, Identifiable {
    case market
    case limit
    case stop
    case stopLimit = "stop_limit"

    var id: String { rawValue }

    var title: String {
        switch self {
        case .market: return "Market"
        case .limit: return "Limit"
        case .stop: return "Stop"
        case .stopLimit: return "Stop limit"
        }
    }

    var needsLimitPrice: Bool { self == .limit || self == .stopLimit }
    var needsStopPrice: Bool { self == .stop || self == .stopLimit }
}

// MARK: - New order

/// The owner's own order, sent to the desk as a proposal. Nothing reaches an exchange from here: what comes
/// back is a proposal the Proposals tab then approves the usual way.
struct TradingNewOrderSheet: View {
    let store: TradingStore

    @Environment(\.dismiss) private var dismiss
    @State private var venue = ""
    @State private var symbol = ""
    @State private var side = TradingSheetSide.buy
    @State private var orderType = TradingSheetOrderType.market
    @State private var sizedByAmount = true
    @State private var quantity = ""
    @State private var amount = ""
    @State private var limitPrice = ""
    @State private var stopPrice = ""
    @State private var refused = ""

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if store.watchVenues.isEmpty {
                        Text(verbatim: "The desk has not named a venue yet, so there is nothing to send an order to.")
                            .font(LucinaTokens.Fonts.footnote)
                            .foregroundStyle(Theme.textSecondary)
                    } else {
                        Picker(tradingVenueTitle, selection: $venue) {
                            ForEach(store.watchVenues, id: \.self) { name in
                                Text(verbatim: TradingFormat.venue(name)).tag(name)
                            }
                        }
                        .pickerStyle(.menu)
                    }
                    TextField(text: $symbol, prompt: Text(verbatim: "BTC-EUR")) { Text(verbatim: "Symbol") }
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("trading-order-symbol")
                } header: {
                    Text(verbatim: "What")
                }
                Section {
                    Picker(tradingSideTitle, selection: $side) {
                        ForEach(TradingSheetSide.allCases) { choice in
                            Text(verbatim: choice.title).tag(choice)
                        }
                    }
                    .pickerStyle(.segmented)
                    Picker(tradingOrderTypeTitle, selection: $orderType) {
                        ForEach(TradingSheetOrderType.allCases) { kind in
                            Text(verbatim: kind.title).tag(kind)
                        }
                    }
                    .pickerStyle(.menu)
                } header: {
                    Text(verbatim: "How")
                }
                Section {
                    if orderType == .market {
                        Picker(tradingSizeTitle, selection: $sizedByAmount) {
                            Text(verbatim: "Amount of money").tag(true)
                            Text(verbatim: "Quantity of the asset").tag(false)
                        }
                        .pickerStyle(.inline)
                        if sizedByAmount {
                            amountField
                        } else {
                            quantityField
                        }
                    } else {
                        quantityField
                    }
                    if orderType.needsLimitPrice { limitField }
                    if orderType.needsStopPrice { stopField }
                } header: {
                    Text(verbatim: "Size")
                } footer: {
                    Text(verbatim: "A market order sized by money spends that much of the venue's cash. The desk "
                            + "prices the order itself when it reaches the exchange.")
                }
                if !refused.isEmpty {
                    Section { Text(verbatim: refused).foregroundStyle(Theme.negative) }
                }
            }
            .navigationTitle(Text(verbatim: "New order"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button { dismiss() } label: { Text(verbatim: "Cancel") }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if store.isBusy("create") {
                        ProgressView()
                    } else {
                        Button { send() } label: { Text(verbatim: "Send to desk") }
                            .disabled(store.watchVenues.isEmpty)
                            .accessibilityIdentifier("trading-order-send")
                    }
                }
            }
            .onAppear { if venue.isEmpty { venue = store.watchVenues.first ?? "" } }
        }
        .lucinaSheet()
        .presentationDetents([.medium, .large])
    }

    private var amountField: some View {
        numberField(title: "Amount", unit: store.baseCurrency, text: $amount, identifier: "trading-order-amount")
    }

    private var quantityField: some View {
        numberField(title: "Quantity", unit: nil, text: $quantity, identifier: "trading-order-quantity")
    }

    private var limitField: some View {
        numberField(title: "Limit price", unit: nil, text: $limitPrice, identifier: "trading-order-limit")
    }

    private var stopField: some View {
        numberField(title: "Stop price", unit: nil, text: $stopPrice, identifier: "trading-order-stop")
    }

    private func numberField(title: String, unit: String?, text: Binding<String>, identifier: String) -> some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            TextField(text: text, prompt: Text(verbatim: "0.00")) { Text(verbatim: title) }
                .keyboardType(.decimalPad)
                .accessibilityIdentifier(identifier)
            if let unit { Text(verbatim: unit).foregroundStyle(Theme.textSecondary) }
        }
    }

    private func send() {
        guard let request = build() else { return }
        Task { if await store.createProposal(request) { dismiss() } }
    }

    /// The order as the desk takes it: what the owner typed, with the fields the type does not use left out.
    private func build() -> TradingProposalRequest? {
        let pair = symbol.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !venue.isEmpty else { return refuse("Pick the venue the order is for.") }
        guard pair.count >= 2 else { return refuse("Write the symbol, like BTC-EUR.") }
        let chosenQuantity = number(quantity)
        let chosenAmount = number(amount)
        let chosenLimit = number(limitPrice)
        let chosenStop = number(stopPrice)
        if orderType == .market {
            if sizedByAmount, chosenAmount == nil { return refuse("Write how much money the order may spend.") }
            if !sizedByAmount, chosenQuantity == nil { return refuse("Write how much of the asset to trade.") }
        } else if chosenQuantity == nil {
            return refuse("Write how much of the asset to trade.")
        }
        if orderType.needsLimitPrice, chosenLimit == nil { return refuse("A limit order needs its limit price.") }
        if orderType.needsStopPrice, chosenStop == nil { return refuse("This order type needs its stop price.") }
        refused = ""
        return TradingProposalRequest(venue: venue,
                                      symbol: pair,
                                      side: side.rawValue,
                                      orderType: orderType.rawValue,
                                      quantity: chosenQuantity,
                                      amountQuote: orderType == .market && sizedByAmount ? chosenAmount : nil,
                                      limitPrice: chosenLimit,
                                      stopPrice: chosenStop)
    }

    /// A number as the owner wrote it, with either kind of decimal mark.
    private func number(_ raw: String) -> Double? {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: " ", with: "")
            .replacingOccurrences(of: ",", with: ".")
        guard let value = Double(text), value.isFinite, value > 0 else { return nil }
        return value
    }

    private func refuse(_ line: String) -> TradingProposalRequest? {
        refused = line
        return nil
    }
}

// MARK: - Watchlist

/// One symbol added to the list the desk follows, and the strategies assigned to it.
struct TradingAddSymbolSheet: View {
    let store: TradingStore

    @Environment(\.dismiss) private var dismiss
    @State private var symbol = ""
    @State private var venue = ""
    @State private var chosen: [String] = []
    @State private var refused = ""

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField(text: $symbol, prompt: Text(verbatim: "BTC-EUR")) { Text(verbatim: "Symbol") }
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("trading-watch-symbol")
                    if store.watchVenues.isEmpty {
                        TextField(text: $venue, prompt: Text(verbatim: "bitvavo")) { Text(verbatim: "Venue") }
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    } else {
                        Picker(tradingVenueTitle, selection: $venue) {
                            ForEach(store.watchVenues, id: \.self) { name in
                                Text(verbatim: TradingFormat.venue(name)).tag(name)
                            }
                        }
                        .pickerStyle(.menu)
                    }
                } header: {
                    Text(verbatim: "What to follow")
                }
                if !store.strategies.isEmpty {
                    Section {
                        ForEach(store.strategies) { strategy in
                            Toggle(isOn: Binding(get: { chosen.contains(strategy.id) },
                                                 set: { on in set(strategy.id, on: on) })) {
                                Text(verbatim: strategy.name)
                            }
                        }
                    } header: {
                        Text(verbatim: tradingStrategyTitle)
                    } footer: {
                        Text(verbatim: "A symbol with no strategy is watched but never traded.")
                    }
                }
                if !refused.isEmpty {
                    Section { Text(verbatim: refused).foregroundStyle(Theme.negative) }
                }
            }
            .navigationTitle(Text(verbatim: "Add Symbol"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button { dismiss() } label: { Text(verbatim: "Cancel") }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button { add() } label: { Text(verbatim: "Add") }
                        .accessibilityIdentifier("trading-watch-add")
                }
            }
            .onAppear { if venue.isEmpty { venue = store.watchVenues.first ?? "" } }
        }
        .lucinaSheet()
        .presentationDetents([.medium, .large])
    }

    private func set(_ id: String, on: Bool) {
        chosen = on ? chosen + [id] : chosen.filter { $0 != id }
    }

    private func add() {
        let pair = symbol.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard pair.count >= 2 else {
            refused = "Write the symbol the desk should follow, like BTC-EUR."
            return
        }
        guard !venue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            refused = "Write which venue this symbol is traded on."
            return
        }
        refused = ""
        store.addWatch(symbol: pair, venue: venue.trimmingCharacters(in: .whitespacesAndNewlines), strategies: chosen)
        dismiss()
    }
}

// MARK: - Approval

/// The second half of an approval: the order in the owner's words, the six digits the desk sent, and the minute
/// they are good for. An answer the desk cannot name is left as one — an order that may already be at the
/// exchange is never sent a second time from here.
struct TradingConfirmSheet: View {
    let store: TradingStore
    let approval: TradingPendingApproval

    @State private var entered = ""

    var body: some View {
        NavigationStack {
            Form {
                Section { summary } header: { Text(verbatim: "The order") }
                Section {
                    Text(verbatim: approval.code)
                        .font(LucinaTokens.Fonts.title2.monospacedDigit())
                        .frame(maxWidth: .infinity, alignment: .center)
                    codeField
                    TimelineView(.periodic(from: .now, by: 1)) { context in
                        Text(verbatim: line(for: context.date))
                            .font(LucinaTokens.Fonts.footnote.monospacedDigit())
                            .foregroundStyle(runsOut(at: context.date) ? Theme.negative : Theme.textSecondary)
                    }
                } header: {
                    Text(verbatim: "Say it back")
                } footer: {
                    Text(verbatim: "Typing the code is what proves the owner meant this order, at this price, "
                            + "now. After a minute the desk throws it away and the proposal has to be approved again.")
                }
                if let outcome = store.confirmOutcome {
                    Section { outcomeRows(outcome) } header: { Text(verbatim: "Answer") }
                }
            }
            .navigationTitle(Text(verbatim: "Approve this order"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button { close() } label: {
                        Text(verbatim: store.confirmOutcome == nil ? "Cancel" : "Done")
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if canSend {
                        Button { send() } label: {
                            if store.isBusy("confirm") {
                                ProgressView()
                            } else {
                                Text(verbatim: store.confirmOutcome == nil ? "Confirm" : "Try again")
                            }
                        }
                        .disabled(!ready)
                        .accessibilityIdentifier("trading-confirm-code")
                    }
                }
            }
        }
        .lucinaSheet()
        .presentationDetents([.medium, .large])
    }

    private var summary: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
            HStack(spacing: LucinaTokens.Space.sm) {
                TradingPill(text: approval.proposal.side.uppercased(),
                            color: approval.proposal.isBuy ? Theme.positive : Theme.negative)
                Text(verbatim: approval.proposal.symbol).font(LucinaTokens.Fonts.title3)
                Spacer(minLength: LucinaTokens.Space.xs)
                if !approval.proposal.venue.isEmpty {
                    TradingPill(text: TradingFormat.venue(approval.proposal.venue), color: Theme.textSecondary)
                }
            }
            TradingRow(label: "Order", value: orderLine)
            if let quantity = approval.proposal.quantity {
                TradingRow(label: "Quantity", value: TradingFormat.quantity(quantity))
            }
            if let amount = approval.proposal.amountQuote {
                TradingRow(label: "Spends", value: TradingFormat.amount(amount, store.baseCurrency))
            }
            if let value = approval.proposal.estimatedValueEur {
                TradingRow(label: "About", value: "≈ \(TradingFormat.amount(value, store.baseCurrency))")
            }
            if let limit = approval.proposal.limitPrice {
                TradingRow(label: "Limit price", value: TradingFormat.price(limit))
            }
            if let stop = approval.proposal.stopPrice {
                TradingRow(label: "Stop price", value: TradingFormat.price(stop))
            }
            if let risk = approval.proposal.risk {
                TradingRow(label: "Risk gate", value: risk.title, color: risk.isBlocked ? Theme.negative : Theme.positive)
            }
        }
    }

    private var orderLine: String {
        let type = approval.proposal.orderType.replacingOccurrences(of: "_", with: " ")
        return type.isEmpty ? "at \(approval.proposal.venue)" : "\(type) at \(approval.proposal.venue)"
    }

    private var codeField: some View {
        TextField(text: $entered, prompt: Text(verbatim: "6 digits")) { Text(verbatim: "Code") }
            .keyboardType(.numberPad)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .accessibilityLabel(Text(verbatim: "Enter the six digit code"))
            .onChange(of: entered) { _, value in
                let clean = String(value.filter(\.isNumber).prefix(6))
                if clean != value { entered = clean }
            }
    }

    private var ready: Bool { entered.count == 6 && !expired && !store.isBusy("confirm") }

    /// A code the desk refused can be typed again. An order that went through, or one the desk cannot name,
    /// is never sent a second time from here.
    private var canSend: Bool {
        guard let outcome = store.confirmOutcome else { return true }
        if case .failed = outcome { return true }
        return false
    }

    private func send() {
        guard store.confirmOutcome != nil else {
            Task { await store.confirm(code: entered) }
            return
        }
        store.confirmOutcome = nil
    }

    private var expired: Bool { runsOut(at: Date()) }

    private func runsOut(at now: Date) -> Bool {
        guard let expires = approval.expiresAt else { return false }
        return expires <= now
    }

    private func line(for now: Date) -> String {
        guard let expires = approval.expiresAt else { return "This code does not expire on its own." }
        let left = Int(expires.timeIntervalSince(now).rounded())
        guard left > 0 else { return "The code has run out. Close this and approve the order again." }
        let seconds = left % 60
        return "Good for \(left / 60):\(seconds < 10 ? "0" : "")\(seconds)"
    }

    @ViewBuilder private func outcomeRows(_ outcome: TradingConfirmOutcome) -> some View {
        switch outcome {
        case let .placed(line):
            Label { Text(verbatim: line) } icon: { Image(systemName: "checkmark.circle.fill") }
                .foregroundStyle(Theme.positive)
            Text(verbatim: "The Desk tab shows the order once the venue has answered for it.")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
        case let .failed(line):
            Label { Text(verbatim: line) } icon: { Image(systemName: "xmark.octagon.fill") }
                .foregroundStyle(Theme.negative)
            Text(verbatim: "Nothing was sent. Read the digits off the desk again, correct them and try again.")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
        case .unknown:
            Label {
                Text(verbatim: "The desk never learned whether the exchange took this order.")
            } icon: {
                Image(systemName: "questionmark.diamond.fill")
            }
            .foregroundStyle(Theme.warning)
            Text(verbatim: "Do not send this order again from here: it may already be working at the exchange. "
                    + "Open the Desk tab and read what the venue holds before doing anything else with it.")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    /// Closing the sheet is the store letting go of the approval: the same thing the presentation is keyed on.
    private func close() {
        store.pendingApproval = nil
        store.confirmOutcome = nil
    }
}
