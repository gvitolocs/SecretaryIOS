import Foundation
import Observation

/// The owner's mailboxes on LuciMail. The phone is signed in to Secretary; LuciMail holds the mailboxes.
@Observable
@MainActor
final class MailStore {
    private(set) var accounts: [MailAccount] = []
    private(set) var isLoading = false
    private(set) var hasLoaded = false
    private(set) var loadError: String?

    @ObservationIgnored private let api: () -> MailAPI?
    @ObservationIgnored private var generation = 0

    init(api: @escaping () -> MailAPI?) {
        self.api = api
    }

    var readable: [MailAccount] { accounts.filter(\.canList) }

    func load() async {
        guard let api = api() else {
            loadError = String(localized: "Sign in to Secretary to read your mail.")
            return
        }
        generation += 1
        let generation = generation
        if !hasLoaded { isLoading = true }
        defer { if generation == self.generation { isLoading = false } }
        do {
            let accounts = try await api.accounts()
            guard generation == self.generation else { return }
            self.accounts = accounts
            hasLoaded = true
            loadError = nil
        } catch {
            guard generation == self.generation else { return }
            loadError = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load your mail.")
        }
    }
}
