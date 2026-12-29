import Foundation

// "Play on TV" (TC-C049, web/src/api/screens.ts): a cast by reference. The app names one item of the
// media library and the screen fetches it from the media server itself, with its own session — so
// nothing here carries the film, a token or an address of the television, and every request of it
// goes to the app's own server through APIClient (device auth, endpoint fallback).
//
// GET  /v1/screens              -> {ok:true, screens:[{id, name, icon, plays, online}]}
// POST /v1/screens/{id}/play    -> the screen's own answer with its status; the gateway's 502
//                                  screen_unreachable when nothing answered, and its 404 not_a_screen
//                                  for an id that is not a screen.
//
// The words the owner reads are the web app's (web/src/i18n/dict/screens.ts), so a cast says the same
// thing on the phone as on the laptop.

/// What a screen plays. The contract's two words; any other word in a screen's list is not a kind.
enum ScreenKind: String, Codable, Hashable, Sendable {
    case video, photo
}

/// Which library the item is in; the screen finds it there. The gateway's table knows only these two,
/// so the Drive has no button: its items are not castable.
enum PlayScope: String, Codable, Hashable, Sendable {
    case films, gallery
}

/// One screen that declared `play-media` in its manifest.
struct CastScreen: Identifiable, Hashable, Sendable {
    let id: String
    let name: String
    let icon: String?
    let plays: [ScreenKind]
    let online: Bool

    /// A screen as the list gives it: an id is the one thing it must have to be a screen, its name
    /// falls back to that id, a kind we do not know is not a kind, and only `online: true` is awake.
    static func normalize(_ raw: JSONValue) -> CastScreen? {
        guard let id = raw["id"]?.nonEmptyString else { return nil }
        return CastScreen(id: id,
                          name: raw["name"]?.nonEmptyString ?? id,
                          icon: raw["icon"]?.stringValue,
                          plays: (raw["plays"]?.arrayValue ?? []).compactMap { ScreenKind(rawValue: $0.stringValue ?? "") },
                          online: raw["online"]?.boolValue == true)
    }
}

/// The body of a play request. Only the fields the contract's table allows, and the two optional ones
/// are left out entirely when the owner did not give them: the gateway refuses a body with a field it
/// does not know, an empty album or a negative minute.
struct CastRequest: Encodable, Hashable, Sendable {
    let kind: ScreenKind
    /// The media item's id, as the library gives it. Never bytes, never a token.
    let item: String
    let scope: PlayScope
    /// The album the owner is in, so next and previous stay inside it.
    var album: String?
    /// Where to start a video; absent means the screen's own saved position, else the start.
    var positionMs: Int?
}

/// What can go wrong. `not_a_screen` is the gateway's "that id is not a screen": it reads to the owner
/// exactly as `screenUnreachable` does and is kept apart because it also says the list the button was
/// built from is out of date.
enum CastFailure: String, Codable, Hashable, Sendable {
    case badRequest = "bad_request"
    case notFound = "not_found"
    case busy
    case unsupported
    case screenUnreachable = "screen_unreachable"
    case notAScreen = "not_a_screen"
}

/// The two states a screen's `200` may name.
enum CastState: String, Hashable, Sendable {
    case playing, opening
}

/// Where the queue the player is on came from, for "Play on TV". The web names a library only for an
/// item it knows — a page states it, and where the item's library is not known there is no button — so
/// this is nil for a chat file and for the Drive, whose items a screen cannot open.
struct CastSource: Hashable, Sendable {
    let scope: PlayScope
    /// The album the owner was in when the queue started, so next and previous stay inside it.
    var album: String?

    /// The item as a screen would be asked for it. The player casts a video, not a song.
    func request(for item: MediaItem) -> CastRequest? {
        guard item.isVideo else { return nil }
        return CastRequest(kind: .video, item: item.id, scope: scope, album: album)
    }
}

/// A screen's answer: it took the item, or it (or the way to it) refused.
enum CastResult: Hashable, Sendable {
    case cast(state: CastState, item: String)
    case refused(CastFailure, message: String)
}

/// The line near the button after a press: one short sentence per answer of the contract.
enum CastNotice: Hashable, Sendable {
    case playing(name: String)
    case opening(name: String)
    case unreachable
    case unsupported
    case busy
    case notFound
    case badRequest

    init(_ result: CastResult, name: String) {
        switch result {
        case let .cast(state, _): self = state == .opening ? .opening(name: name) : .playing(name: name)
        case let .refused(failure, _):
            switch failure {
            case .badRequest: self = .badRequest
            case .notFound: self = .notFound
            case .busy: self = .busy
            case .unsupported: self = .unsupported
            // A screen the gateway no longer knows reads as one that did not answer; nothing here
            // changed for the owner.
            case .screenUnreachable, .notAScreen: self = .unreachable
            }
        }
    }
}

struct ScreensAPI: Sendable {
    let client: APIClient

    /// `GET /v1/screens`. A body that is not a list of screens is no screens, and one that is not JSON
    /// at all throws: the store keeps what it knew.
    func screens() async throws -> [CastScreen] {
        let page: JSONValue = try await client.get("/v1/screens")
        return (page["screens"]?.arrayValue ?? []).compactMap(CastScreen.normalize)
    }

    /// `POST /v1/screens/{id}/play`. A refusal comes back as a result, never as a thrown error to show:
    /// the owner reads one line, and nothing is called a cast until a screen says it took it. The bounds of
    /// the contract are applied here, where the request is built, so no caller can send an empty album or a
    /// minute before the start (screens.ts:150-151).
    func play(id: String, _ asked: CastRequest) async -> CastResult {
        var req = asked
        if req.album?.isEmpty == true { req.album = nil }
        req.positionMs = req.positionMs.map { max(0, $0) }
        // The body is one string, one id and two or three short fields: were it ever unbuildable, what
        // goes out is `{}` and the gateway's own 400 `bad_request` answers it.
        let body = (try? APIClient.encoder.encode(req)) ?? Data("{}".utf8)
        let path = "/v1/screens/\(MediaAPI.encode(id))/play"
        do {
            // Every non-2xx of the contract answers flat `{ok:false, error, message}`, so the refusal's
            // own words are read from the body rather than from an `APIError` that has lost its status.
            let response = try await client.send("POST", path, body: body, passThrough: Set(400..<600), idempotent: false)
            return Self.outcome(status: response.status, body: response.data, asked: req.item)
        } catch {
            let api = APIError.wrap(error)
            return .refused(Self.failure(code: api.code, status: api.status), message: api.userMessage)
        }
    }

    /// One answer, as the contract reads it. Success is the screen's own word `ok: true` and only that
    /// word: an answer that does not say it is not a cast, whether it says it failed (a pass-through
    /// that lost its status) or says nothing at all (an empty body, a proxy's HTML page, a plugin that
    /// quoted `"false"`). A state we do not know is read as playing.
    static func outcome(status: Int, body: Data, asked: String) -> CastResult {
        let answer = (try? APIClient.decoder.decode(JSONValue.self, from: body)) ?? .null
        // A screen answers flat (`{ok:false, error, message}`); the server's own envelope names its code
        // inside `error`, and both are the same one word.
        let named = answer["error"]?.nonEmptyString ?? answer["code"]?.nonEmptyString ?? answer["error"]?["code"]?.nonEmptyString
        if (200..<300).contains(status), answer["ok"]?.boolValue == true {
            return .cast(state: answer["state"]?.stringValue == "opening" ? .opening : .playing,
                         item: answer["item"]?.stringValue ?? asked)
        }
        return .refused(failure(code: named, status: status), message: answer["message"]?.stringValue ?? "")
    }

    /// The contract's answer, the gateway's own, or no answer at all: the one word the caller asks for.
    /// Only the screen's own `not_found` may say the item is missing — a 404 naming no code of the
    /// contract is not an answer from a screen at all, so it gets the neutral line.
    static func failure(code: String?, status: Int) -> CastFailure {
        switch code ?? "" {
        case "bad_request": return .badRequest
        case CastFailure.notAScreen.rawValue: return .notAScreen
        case "not_found": return .notFound
        case "busy": return .busy
        case "unsupported": return .unsupported
        default:
            if status == 409 { return .busy }
            if status == 415 { return .unsupported }
            return .screenUnreachable
        }
    }
}
