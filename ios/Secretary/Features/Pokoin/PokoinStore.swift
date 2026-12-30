import Foundation
import Observation

/// `GET /v1/pokoin/overview` authenticated with this device's token.
struct PokoinAPI: Sendable {
    let client: APIClient

    func overview(fresh: Bool) async throws -> PokoinOverview {
        try await client.get(
            "/v1/pokoin/overview",
            query: fresh ? [URLQueryItem(name: "fresh", value: "1")] : [],
            timeout: 20
        )
    }
}

@Observable
@MainActor
final class PokoinStore {
    private(set) var overview: PokoinOverview?
    var error: String?
    private(set) var isLoading = false
    private(set) var loadedAt: Date?
    var tab: PokoinTab = .overview

    @ObservationIgnored var onTransportError: ((APIError) -> Void)?
    @ObservationIgnored private let api: () -> PokoinAPI?
    @ObservationIgnored private var generation = 0

    init(api: @escaping () -> PokoinAPI?) {
        self.api = api
    }

    func load(fresh: Bool = false) async {
        guard !Task.isCancelled, !isLoading || fresh, let api = api() else { return }
        generation += 1
        let mine = generation
        isLoading = true
        defer { if mine == generation { isLoading = false } }
        do {
            let next = try await api.overview(fresh: fresh)
            guard mine == generation, !Task.isCancelled else { return }
            overview = next
            loadedAt = Date()
            error = nil
        } catch is CancellationError {
            return
        } catch {
            guard mine == generation, !Task.isCancelled else { return }
            let e = APIError.wrap(error)
            self.error = e.userMessage
            if e.endsSession { onTransportError?(e) }
        }
    }

    func reset() {
        generation += 1
        overview = nil
        error = nil
        isLoading = false
        loadedAt = nil
        tab = .overview
    }
}
