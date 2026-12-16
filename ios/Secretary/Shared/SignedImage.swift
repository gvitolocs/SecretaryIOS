import SwiftUI
import UIKit

// Pictures behind the plugins' signed URLs (`/v1/instagram/s/…`, `/v1/pixiv/s/…`, `/v1/nclient/s/…`): each carries
// its own HMAC, so no auth header is sent (p1's Caddy strips it anyway). Decoded pictures stay in memory for the
// session; the bytes go through URLCache, so a re-shown tile doesn't download again.

/// Loads and caches the plugins' pictures.
actor SignedImageLoader {
    static let shared = SignedImageLoader()

    /// One download and the callers waiting for it: the download stops when the last of them goes away, so a view that
    /// disappeared mid-flight leaves no task running forever. Waiters are named, so leaving twice is leaving once.
    private struct Flight {
        let token: UUID
        let task: Task<UIImage?, Never>
        var waiters: Set<UUID>
    }

    private let memory: NSCache<NSURL, UIImage> = {
        let cache = NSCache<NSURL, UIImage>()
        cache.totalCostLimit = 150 * 1024 * 1024
        return cache
    }()
    private var inFlight: [URL: Flight] = [:]
    private let session: URLSession = {
        let configuration = URLSessionConfiguration.default
        configuration.urlCache = URLCache(memoryCapacity: 32 * 1024 * 1024, diskCapacity: 256 * 1024 * 1024)
        configuration.requestCachePolicy = .returnCacheDataElseLoad
        configuration.httpCookieAcceptPolicy = .never
        configuration.httpShouldSetCookies = false
        configuration.httpMaximumConnectionsPerHost = 8
        return URLSession(configuration: configuration)
    }()

    nonisolated func cached(_ url: URL) -> UIImage? { memory.object(forKey: url as NSURL) }

    /// The picture, or nil when it could not be loaded (the caller shows its placeholder).
    func image(_ url: URL) async -> UIImage? {
        if let hit = memory.object(forKey: url as NSURL) { return hit }
        let waiter = UUID()
        let flight: Flight
        if var joined = inFlight[url] {
            joined.waiters.insert(waiter)
            inFlight[url] = joined
            flight = joined
        } else {
            let session = session
            let task = Task<UIImage?, Never> { [weak self] in
                guard let (data, response) = try? await session.data(from: url),
                      (response as? HTTPURLResponse).map({ (200..<300).contains($0.statusCode) }) ?? false,
                      let picture = UIImage(data: data) else { return nil }
                let image = picture.preparingForDisplay() ?? picture
                // Cached by whoever downloads them: a caller that went away midway leaves the picture behind.
                await self?.storeCached(image, for: url)
                return image
            }
            flight = Flight(token: UUID(), task: task, waiters: [waiter])
            inFlight[url] = flight
        }
        let token = flight.token
        let image = await withTaskCancellationHandler {
            await flight.task.value
        } onCancel: {
            Task { [weak self] in await self?.left(url, flight: token, waiter: waiter) }
        }
        if !Task.isCancelled { await left(url, flight: token, waiter: waiter) }
        return image
    }

    /// The decoded picture, kept by the loader: the cache is not `Sendable`, so only this actor touches it.
    private func storeCached(_ image: UIImage, for url: URL) {
        let cost = Int(image.size.width * image.size.height * image.scale * image.scale * 4)
        memory.setObject(image, forKey: url as NSURL, cost: cost)
    }

    /// One waiter less for this download; the last one's leaving cancels it. A waiter that already left is not
    /// counted twice, so the cancel handler and the normal cleanup can both run harmlessly.
    private func left(_ url: URL, flight token: UUID, waiter: UUID) {
        guard var flight = inFlight[url], flight.token == token else { return }
        guard flight.waiters.remove(waiter) != nil else { return }
        guard !flight.waiters.isEmpty else {
            inFlight[url] = nil
            flight.task.cancel()
            return
        }
        inFlight[url] = flight
    }
}

/// A signed plugin picture; `placeholder` until it loads (and when it fails).
struct SignedImage<Placeholder: View>: View {
    let url: URL?
    var contentMode: ContentMode = .fill
    @ViewBuilder var placeholder: () -> Placeholder
    @State private var image: UIImage?

    init(url: URL?, contentMode: ContentMode = .fill, @ViewBuilder placeholder: @escaping () -> Placeholder) {
        self.url = url
        self.contentMode = contentMode
        self.placeholder = placeholder
        _image = State(initialValue: url.flatMap { SignedImageLoader.shared.cached($0) })
    }

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image).resizable().aspectRatio(contentMode: contentMode)
            } else {
                placeholder()
            }
        }
        .task(id: url) {
            guard let url else { image = nil; return }
            if let hit = SignedImageLoader.shared.cached(url) { image = hit; return }
            image = nil
            let loaded = await SignedImageLoader.shared.image(url)
            // The view was reused for another picture while this one was on its way: the old answer stays out of it.
            guard !Task.isCancelled else { return }
            image = loaded
        }
    }
}

extension SignedImage where Placeholder == SignedImagePlaceholder {
    init(url: URL?, contentMode: ContentMode = .fill, symbol: String = "photo") {
        self.init(url: url, contentMode: contentMode) { SignedImagePlaceholder(symbol: symbol) }
    }
}

/// The field colour with a faint symbol.
struct SignedImagePlaceholder: View {
    var symbol = "photo"

    var body: some View {
        ZStack {
            Rectangle().fill(Theme.field)
            Image(systemName: symbol).foregroundStyle(Theme.textTertiary)
        }
    }
}

extension APIClient {
    /// A signed path from a plugin answer (`/v1/…/s/…`) as an absolute URL on the endpoint in use.
    /// Absolute http(s) URLs are kept; anything else is nil.
    func absolute(_ path: String?) -> URL? {
        guard let path, !path.isEmpty else { return nil }
        if path.hasPrefix("/"), !path.hasPrefix("//") { return URL(string: path, relativeTo: baseURL)?.absoluteURL }
        guard let url = URL(string: path), let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http" else { return nil }
        return url
    }
}
