import Foundation
import SwiftUI

// Shared albums: the links made from the Gallery, and the pictures that people with a link added and that
// wait for the owner (crates/lucina-media: share_http.rs, share_guest.rs; the web app's /gallery/shared).

/// One link (`GET /v1/media/shares`).
struct AlbumShare: Decodable, Identifiable, Hashable, Sendable {
    let token: String
    var title: String?
    var count: Int
    var coverThumb: String?
    var expiresAt: String?
    var views: Int
    var allowOriginal: Bool
    /// People with the link may add pictures. Servers before 2027-01-01 do not send it.
    var allowUpload: Bool?
    /// Not turned off and not expired.
    var live: Bool
    var publicPath: String

    var id: String { token }
    /// The address to hand out: always the public host, whatever address the app itself talks to.
    var url: URL { URL(string: publicPath, relativeTo: ServerConfig.production)?.absoluteURL ?? ServerConfig.production }
    var expires: Date? { expiresAt.flatMap(GalleryFormat.parse) }

    private enum CodingKeys: String, CodingKey {
        case token, title, count, views, live
        case coverThumb = "cover_thumb"
        case expiresAt = "expires_at"
        case allowOriginal = "allow_original"
        case allowUpload = "allow_upload"
        case publicPath = "public_path"
    }
}

/// A picture someone added through a link; nobody but the owner sees it before the approval.
struct GuestPicture: Decodable, Identifiable, Hashable, Sendable {
    let id: String
    var guest: String?
    var title: String
    var preview: String
}

struct GuestDecision: Decodable, Equatable, Sendable {
    struct Approved: Decodable, Equatable, Sendable { let id: String }
    struct Failed: Decodable, Equatable, Sendable { let id: String }
    let approved: [Approved]
    let rejected: [String]
    let failed: [Failed]

    /// The pictures that no longer wait.
    var decided: Set<String> { Set(approved.map(\.id)).union(rejected) }
}

extension GalleryAPI {
    func shares() async throws -> [AlbumShare] {
        struct Page: Decodable { let shares: [AlbumShare] }
        let page: Page = try await client.get("/v1/media/shares")
        return page.shares
    }

    /// `days` nil: the link works until it is turned off.
    func shareAlbum(_ album: String, days: Int?, originals: Bool, uploads: Bool) async throws -> AlbumShare {
        struct Body: Encodable { let expires_in_days: Int?; let allow_original: Bool; let allow_upload: Bool }
        return try await client.send("POST", "/v1/media/albums/\(MediaAPI.encode(album))/shares",
                                     body: Body(expires_in_days: days, allow_original: originals, allow_upload: uploads))
    }

    func setUploads(_ token: String, _ allow: Bool) async throws -> AlbumShare {
        struct Body: Encodable { let allow_upload: Bool }
        return try await client.send("PATCH", "/v1/media/shares/\(MediaAPI.encode(token))", body: Body(allow_upload: allow))
    }

    func turnOff(_ token: String) async throws {
        _ = try await client.send("DELETE", "/v1/media/shares/\(MediaAPI.encode(token))", body: nil)
    }

    func guestPictures() async throws -> [GuestPicture] {
        struct Page: Decodable { let uploads: [GuestPicture] }
        let page: Page = try await client.get("/v1/media/share-uploads")
        return page.uploads
    }

    func decide(approve: [String] = [], reject: [String] = []) async throws -> GuestDecision {
        struct Body: Encodable { let approve: [String]; let reject: [String] }
        return try await client.send("POST", "/v1/media/share-uploads/decide", body: Body(approve: approve, reject: reject), timeout: 120)
    }

    /// The preview needs the app's key, so it is not a picture `AsyncImage` can load.
    func guestPreview(_ picture: GuestPicture) async throws -> Data {
        try await client.send("GET", picture.preview, body: nil).data
    }
}

@Observable
@MainActor
final class SharedAlbumsStore {
    private(set) var shares: [AlbumShare] = []
    private(set) var waiting: [GuestPicture] = []
    private(set) var loaded = false
    /// The pictures on their way out, and whether they were approved.
    private(set) var leaving: [String: Bool] = [:]
    var error: String?
    @ObservationIgnored private let api: () -> GalleryAPI

    init(api: @escaping () -> GalleryAPI) { self.api = api }

    var live: [AlbumShare] { shares.filter(\.live) }
    var busy: Bool { !leaving.isEmpty }

    func reload() async {
        do {
            let client = api()
            async let links = client.shares()
            async let pictures = client.guestPictures()
            shares = try await links
            waiting = try await pictures
            error = nil
        } catch is CancellationError {
        } catch {
            self.error = error.localizedDescription
        }
        loaded = true
    }

    /// The picture to show after `id` when `gone` leave: the one after it, or the one before the last.
    nonisolated static func next(after id: String, in list: [GuestPicture], without gone: Set<String>) -> GuestPicture? {
        guard let at = list.firstIndex(where: { $0.id == id }) else { return nil }
        let rest = list.filter { !gone.contains($0.id) }
        return rest.isEmpty ? nil : rest[min(at, rest.count - 1)]
    }

    /// Approves or rejects, and returns the pictures that no longer wait.
    @discardableResult
    func decide(_ ids: [String], approve: Bool) async -> Set<String> {
        guard !busy, !ids.isEmpty else { return [] }
        withAnimation(.easeIn(duration: 0.25)) { leaving = Dictionary(uniqueKeysWithValues: ids.map { ($0, approve) }) }
        error = nil
        do {
            let done = try await api().decide(approve: approve ? ids : [], reject: approve ? [] : ids)
            withAnimation(.spring(duration: 0.45, bounce: 0.2)) {
                waiting.removeAll { done.decided.contains($0.id) }
                leaving = [:]
            }
            if !done.failed.isEmpty { error = String(localized: "That didn't work. Try again.") }
            if !done.failed.isEmpty || approve { await reload() }
            return done.decided
        } catch {
            withAnimation(.spring(duration: 0.35)) { leaving = [:] }
            self.error = String(localized: "That didn't work. Try again.")
            return []
        }
    }

    func setUploads(_ share: AlbumShare, _ allow: Bool) async {
        await change { try await $0.setUploads(share.token, allow) }
    }

    func turnOff(_ share: AlbumShare) async {
        await change { api in
            try await api.turnOff(share.token)
            var off = share
            off.live = false
            return off
        }
    }

    private func change(_ work: (GalleryAPI) async throws -> AlbumShare) async {
        error = nil
        do {
            let new = try await work(api())
            withAnimation(.spring(duration: 0.35)) {
                if let i = shares.firstIndex(where: { $0.token == new.token }) { shares[i] = new }
            }
        } catch {
            self.error = String(localized: "That didn't work. Try again.")
        }
    }

    func share(_ album: GalleryAlbum, days: Int?, originals: Bool, uploads: Bool) async -> AlbumShare? {
        do {
            let made = try await api().shareAlbum(album.id, days: days, originals: originals, uploads: uploads)
            withAnimation(.spring(duration: 0.45)) { shares.insert(made, at: 0) }
            return made
        } catch {
            self.error = String(localized: "That didn't work. Try again.")
            return nil
        }
    }

    func preview(_ picture: GuestPicture) async -> UIImage? {
        guard let data = try? await api().guestPreview(picture) else { return nil }
        return await Task.detached(priority: .userInitiated) { UIImage(data: data)?.preparingForDisplay() }.value
    }
}
