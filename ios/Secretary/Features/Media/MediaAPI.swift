import Foundation
import UIKit

// The media library and player (docs/media-player.md): GET /v1/media/items, POST
// /v1/media/items/{id}/play, GET/POST /v1/media/progress. Play answers carry tokenised
// `/v1/media/s/...` URLs that AVPlayer loads without a Bearer header.

struct MediaItem: Codable, Identifiable, Hashable, Sendable {
    let id: String
    let kind: String
    let title: String
    var mime: String?
    var album: String?
    var size: Int?
    var durationMs: Int?
    var width: Int?
    var height: Int?
    var posterUrl: String?
    var thumbUrl: String?
    /// What the server says this file's film is (TC-C086). nil for a file that is no film, and for every
    /// file on a server that says nothing — the Theater then shows one card per file, as it did.
    var film: MediaFilm?

    private enum CodingKeys: String, CodingKey {
        case id, kind, title, mime, album, size, width, height, film
        case durationMs = "duration_ms"
        case posterUrl = "poster_url"
        case thumbUrl = "thumb_url"
    }

    var isVideo: Bool { kind == "video" }
    var isAudio: Bool { kind == "audio" }
    var isPhoto: Bool { kind == "photo" }
    var duration: TimeInterval? { durationMs.map { TimeInterval($0) / 1000 } }
}

/// The server's word for the film a file is an edition of (the contract of 2026-12-31): the same `key` on
/// every file of one film is what makes its editions one film.
struct MediaFilm: Codable, Hashable, Sendable {
    /// The same for every file of the same film.
    let key: String
    /// The film's own title, clean: no edition, no year, no disc label.
    let name: String
    var year: Int?
    /// What tells this file from another of the same film, as the file name says it.
    var edition: String?
    /// The series the film is in, nil when it is in none. A film is in at most one.
    var series: MediaSeries?
}

/// A film series: `film.series` on an item, and a row of `GET /v1/media/series`. The list's rows name the
/// series and say nothing about a film's place in it; the place is on the item.
struct MediaSeries: Codable, Hashable, Sendable {
    let id: String
    let name: String
    /// The film's place in the series, nil when it is not known.
    var order: Int?
}

struct MediaPage: Decodable, Sendable {
    let items: [MediaItem]
    let nextCursor: String?
    let albums: [String]

    private enum CodingKeys: String, CodingKey {
        case items
        case nextCursor = "next_cursor"
        case albums
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        items = try c.decode([MediaItem].self, forKey: .items)
        nextCursor = try c.decodeIfPresent(String.self, forKey: .nextCursor)
        albums = (try? c.decodeIfPresent([String].self, forKey: .albums)) ?? []
    }
}

struct SubtitleTrack: Decodable, Identifiable, Hashable, Sendable {
    let id: String
    let lang: String?
    let label: String
    let forced: Bool
    /// `text`, or `image`: DVD/Blu-ray pictures the server reads with OCR.
    let kind: String
    /// `srt`, `ass`, `vobsub`, `pgs`, `subrip`, `dvd_subtitle`...
    let format: String
    /// `file` (next to the video) or `embedded`.
    let source: String
    let url: String

    private enum CodingKeys: String, CodingKey { case id, lang, label, forced, kind, format, source, url }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        lang = try c.decodeIfPresent(String.self, forKey: .lang)
        label = try c.decode(String.self, forKey: .label)
        forced = (try? c.decodeIfPresent(Bool.self, forKey: .forced)) ?? false
        kind = (try? c.decodeIfPresent(String.self, forKey: .kind)) ?? "text"
        format = (try? c.decodeIfPresent(String.self, forKey: .format)) ?? ""
        source = (try? c.decodeIfPresent(String.self, forKey: .source)) ?? "embedded"
        url = try c.decode(String.self, forKey: .url)
    }

    var isImage: Bool { kind == "image" }

    /// The language in the owner's language ("Danish", "dansk"), when known.
    var languageName: String? {
        guard let lang, let name = Locale.current.localizedString(forLanguageCode: lang) else { return nil }
        return name.prefix(1).uppercased() + name.dropFirst()
    }

    /// Menu title: the language, or the label when it says more.
    var displayName: String {
        guard let name = languageName else { return label }
        return label.localizedCaseInsensitiveContains(name) || label.count <= 3 ? name : "\(name) · \(label)"
    }

    /// Menu subtitle: where the track comes from.
    var detail: String {
        var parts: [String] = []
        parts.append(source == "file" ? String(localized: "File") : String(localized: "In the video"))
        if isImage { parts.append(String(localized: "picture, read by OCR")) }
        if forced { parts.append(String(localized: "forced")) }
        return parts.joined(separator: " · ")
    }
}

/// A resume position, same shape as the Rust core and the server.
struct ProgressEntry: Codable, Hashable, Sendable {
    let id: String
    let positionMs: Int
    let durationMs: Int
    let finished: Bool
    let updatedAt: Int
    let device: String?

    private enum CodingKeys: String, CodingKey {
        case id, finished, device
        case positionMs = "position_ms"
        case durationMs = "duration_ms"
        case updatedAt = "updated_at"
    }
}

struct PlayInfo: Decodable, Sendable {
    let id: String
    let kind: String
    let title: String
    /// `direct`, `remux` or `transcode`.
    let mode: String
    let url: String
    let posterUrl: String?
    let durationMs: Int?
    let subtitles: [SubtitleTrack]
    let bitmapSubtitles: Int
    let expiresAt: Int
    let progress: ProgressEntry?
    let resumeMs: Int

    private enum CodingKeys: String, CodingKey {
        case id, kind, title, mode, url, subtitles, progress
        case posterUrl = "poster_url"
        case durationMs = "duration_ms"
        case bitmapSubtitles = "bitmap_subtitles"
        case expiresAt = "expires_at"
        case resumeMs = "resume_ms"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decode(String.self, forKey: .kind)
        title = try c.decode(String.self, forKey: .title)
        mode = try c.decode(String.self, forKey: .mode)
        url = try c.decode(String.self, forKey: .url)
        posterUrl = try c.decodeIfPresent(String.self, forKey: .posterUrl)
        durationMs = try c.decodeIfPresent(Int.self, forKey: .durationMs)
        subtitles = (try? c.decodeIfPresent([SubtitleTrack].self, forKey: .subtitles)) ?? []
        bitmapSubtitles = (try? c.decodeIfPresent(Int.self, forKey: .bitmapSubtitles)) ?? 0
        expiresAt = try c.decode(Int.self, forKey: .expiresAt)
        progress = try? c.decodeIfPresent(ProgressEntry.self, forKey: .progress)
        resumeMs = (try? c.decodeIfPresent(Int.self, forKey: .resumeMs)) ?? 0
    }
}

struct ProgressSync: Decodable, Sendable {
    struct Ack: Decodable, Sendable {
        let id: String
        let updatedAt: Int
        private enum CodingKeys: String, CodingKey {
            case id
            case updatedAt = "updated_at"
        }
    }

    let acks: [Ack]
    let entries: [ProgressEntry]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        acks = (try? c.decodeIfPresent([Ack].self, forKey: .acks)) ?? []
        entries = (try? c.decodeIfPresent([ProgressEntry].self, forKey: .entries)) ?? []
    }

    private enum CodingKeys: String, CodingKey { case acks, entries }
}

struct MediaAPI: Sendable {
    let client: APIClient

    private struct PlayRequest: Encodable {
        let client: String
        let device: String
    }

    private struct ProgressBatch: Encodable {
        let entries: [ProgressEntry]
    }

    func items(kind: String?, query: String = "", cursor: String? = nil, limit: Int = 200) async throws -> MediaPage {
        var q = [URLQueryItem(name: "limit", value: String(limit))]
        if let kind { q.append(URLQueryItem(name: "kind", value: kind)) }
        if !query.isEmpty { q.append(URLQueryItem(name: "q", value: query)) }
        if let cursor { q.append(URLQueryItem(name: "cursor", value: cursor)) }
        return try await client.get("/v1/media/items", query: q)
    }

    /// The series of a scope (`GET /v1/media/series`), in the order of the server's table. The Theater reads
    /// it for that order: a server before the contract does not answer, and the page then orders the series
    /// by name. The counts the answer carries are not what the page shows — the page counts the films it has.
    func series(scope: String) async throws -> [MediaSeries] {
        struct Page: Decodable { let series: [MediaSeries] }
        let page: Page = try await client.get("/v1/media/series",
                                              query: [URLQueryItem(name: "scope", value: scope)])
        return page.series
    }

    func play(id: String) async throws -> PlayInfo {
        let device = await MainActor.run { UIDevice.current.name }
        let path = "/v1/media/items/\(Self.encode(id))/play"
        return try await client.send("POST", path, body: PlayRequest(client: "ios", device: device), idempotent: true)
    }

    func progress(since: Int) async throws -> [ProgressEntry] {
        struct Page: Decodable { let entries: [ProgressEntry] }
        let page: Page = try await client.get("/v1/media/progress", query: [URLQueryItem(name: "since", value: String(since))])
        return page.entries
    }

    func push(_ entries: [ProgressEntry]) async throws -> ProgressSync {
        try await client.send("POST", "/v1/media/progress", body: ProgressBatch(entries: entries), idempotent: true)
    }

    /// A server-relative URL from a play answer, on the endpoint that currently works.
    func absolute(_ path: String) -> URL? {
        URL(string: path, relativeTo: client.baseURL)?.absoluteURL
    }

    static func encode(_ segment: String) -> String {
        segment.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(CharacterSet(charactersIn: "-_.~"))) ?? segment
    }
}

enum MediaFormat {
    static func time(_ seconds: TimeInterval) -> String {
        guard seconds.isFinite, seconds >= 0 else { return "--:--" }
        let s = Int(seconds.rounded(.down))
        return s >= 3600 ? String(format: "%d:%02d:%02d", s / 3600, s / 60 % 60, s % 60) : String(format: "%d:%02d", s / 60, s % 60)
    }
}
