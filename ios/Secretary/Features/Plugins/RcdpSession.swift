import AVFoundation
import Foundation
import Observation
import os
import UIKit

/// What the native viewer is asked to paint.
enum RcdpPicture {
    /// The decoder starts over: a new media session, or a new codec epoch on the same one.
    case reset
    /// One H.264 sample, Annex-B as it came off the wire.
    case video(RcdpVideoFrame)
    /// One whole picture: a PNG or BGRA frame, or the HTTP screenshot of a view that is not streaming.
    case still(UIImage)
}

enum RcdpPointerPhase: String { case move, down, up, cancel }
enum RcdpPointerButton: String { case left, right, middle }

/// Her phone's navigation buttons. The Waydroid screen answers keys, not Android keyevents, so these are
/// the keys it is mapped to — one table, because that mapping is Cua's and can change under us.
enum RcdpAndroidNav: String, CaseIterable, Identifiable {
    case back, home, recents
    var id: String { rawValue }
    var key: String {
        switch self {
        case .back: return "escape" // the Android framework reads Escape as BACK
        case .home: return "home"
        case .recents: return "menu" // app switch has no keysym of its own
        }
    }
    var symbol: String {
        switch self {
        case .back: return "chevron.backward"
        case .home: return "house"
        case .recents: return "square.on.square"
        }
    }
}

/// What went wrong with one attempt, in the few kinds the pipeline treats differently.
enum RcdpFailure: Error, Equatable {
    /// The view is over (a Lucina deploy, a give-back, an expired ticket): only a fresh mint helps.
    case ended
    /// The call answered, and it said no.
    case refused(String)
    /// Lucina, the server or the network did not answer.
    case unreachable(String)

    init(_ error: APIError) {
        switch error.code {
        case "not_found", "view_ended", "gone": self = .ended
        case "not_driving": self = .refused("You are not driving her screen.")
        default:
            self = error.status == 0 ? .unreachable(error.userMessage) : .refused("\(error.userMessage) (\(error.status))")
        }
    }

    /// A gRPC status. Not found, permission denied and unauthenticated all mean the same thing here:
    /// this view is not usable any more.
    init(status: Int, message: String) {
        switch status {
        case 5, 7, 16: self = .ended
        default: self = .refused(message.isEmpty ? "Cua refused with status \(status)." : message)
        }
    }

    var isEnded: Bool { if case .ended = self { return true }; return false }
    var text: String {
        switch self {
        case .ended: return "the view ended"
        case let .refused(message): return message
        case let .unreachable(message): return message
        }
    }
}

/// The shape of `POST /v1/computer/view/{id}/ticket`'s answer (Lucina's own, passed through unwrapped).
struct RcdpTicketReply: Decodable, Sendable {
    let ticket: String
    let mode: String
    let ttlSecs: Int?
}

extension SecretaryAPI {
    /// One gRPC-web call of a live view (`cua.env.v1.<service>/<method>`). The path is a capability URL,
    /// so the device key is deliberately not sent; the Cua ticket rides in `X-Cua-Env-Authorization`.
    func computerGrpc(viewId: String, ticket: String, service: String, method: String,
                     message: [UInt8]) async throws -> [UInt8] {
        let path = "\(ComputerViewTicket.basePath(viewId: viewId))/cua.env.v1.\(service)/\(method)"
        let response: APIClient.Response
        do {
            response = try await client.send("POST", path, body: GrpcWeb.requestBytes(message), timeout: 20,
                                            authenticated: false,
                                            headers: ["Content-Type": "application/grpc-web+proto",
                                                      "Accept": "application/grpc-web+proto",
                                                      "X-Grpc-Web": "1",
                                                      "X-Cua-Env-Authorization": "Bearer \(ticket)"])
        } catch let error as APIError {
            throw RcdpFailure(error)
        }
        switch GrpcWeb.message(response.data, httpStatus: response.status, headers: response.headers) {
        case let .success(bytes): return bytes
        case let .failure(failure):
            switch failure {
            case .malformed: throw RcdpFailure.refused("Cua answered with something that is not a gRPC-web message.")
            case .compressed: throw RcdpFailure.refused("Cua answered with a compressed message.")
            case let .status(code, message): throw RcdpFailure(status: code, message: message)
            }
        }
    }

    /// The same view, its ticket renewed or its mode switched. The body must name the sandbox: the server
    /// fills it in for Lucina, and a renewal without it would land on the default computer.
    func computerViewTicket(_ viewId: String, sandbox: String, mode: String) async throws -> RcdpTicketReply {
        struct Body: Encodable { let sandbox: String; let mode: String }
        return try await client.send("POST", "\(ComputerViewTicket.basePath(viewId: viewId))/ticket",
                                     body: Body(sandbox: sandbox, mode: mode), timeout: 20, idempotent: true)
    }

    /// `GET /v1/computer/screenshot`: her screen as one PNG, for the moments the stream is not up. Main-actor
    /// because a `UIImage` must not cross an isolation boundary on its way back.
    @MainActor func computerScreenshot(_ sandbox: String) async -> UIImage? {
        let query = [URLQueryItem(name: "sandbox", value: sandbox)]
        guard let response = try? await client.send("GET", "/v1/computer/screenshot", query: query, body: nil,
                                                    timeout: 15) else { return nil }
        return UIImage(data: response.data)
    }

    /// The web plugin's input route: the same events with 0…10000 pixel coordinates, for the moments the
    /// media socket is down while the lease is ours.
    func computerInput(_ sandbox: String, events: [RcdpJSON.Object]) async {
        guard !events.isEmpty else { return }
        let body = RcdpJSON.write(["sandbox": .string(sandbox), "events": .array(events.map { RcdpJSON.object($0) })])
        let response: APIClient.Response
        do {
            response = try await client.send("POST", "/v1/computer/input", body: Data(body.utf8), timeout: 10,
                                            idempotent: false)
        } catch {
            return
        }
        _ = response
    }
}

/// The native `rcdp.v2` client of one of her screens: the view ticket and its renewals, Cua's gRPC-web
/// media session, the socket, the picture and her sound, the clipboard, and the input back out.
///
/// One attempt is: mint (`POST /v1/computer/view`, whose secret hides in the URL's fragment and is never
/// logged) → `StreamService/ListTargets` → `StreamService/OpenMedia` → the socket. A view lives in
/// Lucina's memory, so a deploy or a give-back ends it; that attempt is then thrown away whole and
/// retried with a fresh ticket after 1, 2, 4, 8, 16 s, and the fifth failure gives up.
@Observable
@MainActor
final class RcdpSession {
    enum Phase: Equatable {
        case idle
        /// Minting, opening, or connected with no picture yet.
        case connecting
        case live
        /// A drop, waiting out the backoff.
        case reconnecting
        /// The retries ran out; the screen offers Try again.
        case failed(String)
    }

    nonisolated static let log = Logger(subsystem: "tech.getsecretary.app", category: "Rcdp")
    nonisolated static let delays: [TimeInterval] = [1, 2, 4, 8, 16]
    /// Minted and no picture this long: the socket hangs the way a dead one does.
    nonisolated static let connectTimeout: TimeInterval = 20
    /// Live and no frame this long: her screen fell over without closing the socket.
    nonisolated static let stallTimeout: TimeInterval = 12
    /// A screen that stands still may send nothing: after this long she is asked for a frame, so a quiet
    /// picture is not taken for a dead one.
    nonisolated static let quietAfter: TimeInterval = 4
    /// A view ticket is renewed this long before it expires.
    nonisolated static let ticketEarlySecs = 60
    /// How many input batches may wait for the HTTP route before a new one is dropped: a route that is not
    /// answering must not grow the queue without bound.
    nonisolated static let maxInputBatches = 32

    private(set) var phase: Phase = .idle
    /// Her screen's size in pixels: what the stream reports, not what we asked for.
    private(set) var contentSize: CGSize = RcdpGeometry.defaultSize(phone: false)
    private(set) var codecLabel = ""
    private(set) var fps = 0
    /// Her last live picture is still on the glass while a new media session comes up (a take over, a drop).
    private(set) var hasPicture = false
    /// Between watching and driving: the same picture, a new media session under it.
    private(set) var switching = false
    /// Her screen as one PNG, for the moments there is no stream.
    private(set) var still: UIImage?
    /// One line for the screen: what a clipboard pull did, and nothing else.
    private(set) var note: String?
    var muted = true {
        didSet { if muted { audio?.stop() } }
    }

    /// The viewer's picture sink, while it is on screen.
    @ObservationIgnored var onPicture: (@MainActor (RcdpPicture) -> Void)?
    /// Which view that sink belongs to: SwiftUI can install the replacement before it dismantles the one it
    /// replaces, so only the owner may take the sink away. Closures cannot be compared; an identity can.
    @ObservationIgnored var onPictureOwner: ObjectIdentifier?

    @ObservationIgnored private var api: SecretaryAPI?
    @ObservationIgnored private var sandbox = ""
    @ObservationIgnored private(set) var mode = "watch"
    @ObservationIgnored private var viewId: String?
    /// The view's own secret (the gRPC-web calls, and the socket's fallback ticket). Never logged.
    @ObservationIgnored private var envTicket = ""
    @ObservationIgnored private var mediaSessionId = ""
    @ObservationIgnored private var socketPath = ""
    @ObservationIgnored private var ttlSecs = 600
    @ObservationIgnored private var audioRate = 0
    @ObservationIgnored private var audioChannels = 0
    @ObservationIgnored private var epoch = -1
    @ObservationIgnored private var awaitingKeyframe = true
    @ObservationIgnored private var attempt = 0
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var openedAt = Date.distantPast
    @ObservationIgnored private var lastFrameAt = Date.distantPast
    @ObservationIgnored private var askedQuietAt = Date.distantPast
    @ObservationIgnored private var framesInWindow = 0
    @ObservationIgnored private var windowStart = Date()
    @ObservationIgnored private var sequencer = RcdpInputSequencer()
    @ObservationIgnored private var urlSession: URLSession?
    @ObservationIgnored private var socket: URLSessionWebSocketTask?
    @ObservationIgnored private var receiveJob: Task<Void, Never>?
    @ObservationIgnored private var retryJob: Task<Void, Never>?
    @ObservationIgnored private var renewJob: Task<Void, Never>?
    @ObservationIgnored private var pumpJob: Task<Void, Never>?
    /// The `/v1/computer/input` batches waiting their turn, and the one task that sends them in order: a
    /// `down` must never overtake the `up` that belongs to it.
    @ObservationIgnored private var pendingInput: [(sandbox: String, events: [RcdpJSON.Object])] = []
    @ObservationIgnored private var inputJob: Task<Void, Never>?
    @ObservationIgnored private var audio: RcdpAudioPlayer?

    /// The screen is ours to touch: `OpenMedia` asked for the activation policy, so the input goes out.
    var driving: Bool { mode == "control" }
    /// What the viewer's gestures check. Input still works through the HTTP route while the socket is
    /// down, so this is `driving` and not `driving && live`.
    var acceptsInput: Bool { driving }
    var isLive: Bool { phase == .live }

    // MARK: Lifetime (the screen)

    /// Opens her screen. `mode` is "watch" or "control"; another `sandbox` is another view whole.
    func start(api: SecretaryAPI, sandbox: String, mode: String) {
        self.api = api
        let changed = sandbox != self.sandbox
        self.sandbox = sandbox
        self.mode = mode
        if changed {
            stopMedia()
            viewId = nil
            envTicket = ""
            hasPicture = false
            contentSize = RcdpGeometry.defaultSize(phone: sandbox == "android")
        }
        guard case .idle = phase else { return }
        attempt = 0
        open(fresh: true)
    }

    /// Watch or drive. The media session carries the policy, so it starts over with the new one; the view
    /// ticket is renewed rather than minted.
    func setMode(_ mode: String) {
        guard mode != self.mode, !sandbox.isEmpty else { return }
        self.mode = mode
        if mode == "watch" { audio?.stop() }
        attempt = 0
        switching = hasPicture
        open(fresh: viewId == nil || envTicket.isEmpty)
    }

    /// Now: Try again, or back from the background (iOS suspended the socket, so that attempt is worthless).
    func restart() {
        attempt = 0
        open(fresh: true)
    }

    /// The screen went away: socket down, media session closed, nothing left scheduled.
    func stop() {
        guard !sandbox.isEmpty else { return }
        // Past any `mine == generation` check, so a call already in flight (`mintView`, `ListTargets`,
        // `OpenMedia`) lands nowhere and no socket of this attempt is opened behind the screen's back.
        generation &+= 1
        phase = .idle
        attempt = 0
        fps = 0
        hasPicture = false
        switching = false
        closeSocket()
        cancelJobs()
        retryJob?.cancel()
        retryJob = nil
        inputJob?.cancel()
        inputJob = nil
        pendingInput = []
        stopMedia()
        audio = nil
    }

    func clearNote() { note = nil }

    // MARK: One attempt

    private func open(fresh: Bool) {
        guard api != nil, !sandbox.isEmpty else { return }
        retryJob?.cancel()
        retryJob = nil
        cancelJobs()
        stopMedia()
        closeSocket()
        generation &+= 1
        let mine = generation
        let mint = fresh || viewId == nil || envTicket.isEmpty
        openedAt = Date()
        lastFrameAt = Date()
        windowStart = Date()
        framesInWindow = 0
        epoch = -1
        awaitingKeyframe = true
        phase = attempt > 0 ? .reconnecting : .connecting
        Task { [weak self] in await self?.run(generation: mine, mint: mint) }
        if mint { fetchStill() }
    }

    private func run(generation mine: Int, mint: Bool) async {
        do {
            if mint { try await mintView() } else { try await renewView(mine) }
            guard mine == generation else { return }
            let display = try await listTargets(mine)
            guard mine == generation else { return }
            try await openMedia(mine, display: display)
            guard mine == generation else { return }
            connectSocket(mine)
            startPump(mine)
            scheduleRenewal()
        } catch let failure as RcdpFailure {
            guard mine == generation else { return }
            failed(reason: failure.text, ended: failure.isEnded)
        } catch {
            guard mine == generation else { return }
            failed(reason: String(describing: error), ended: false)
        }
    }

    private func mintView() async throws {
        guard let api else { throw RcdpFailure.ended }
        let ticket: ComputerViewTicket
        do {
            ticket = try await api.computerView(sandbox, mode: mode)
        } catch let error as APIError {
            // The same map renewView uses: a 404 or a refused lease is a verdict, not a network hiccup, and
            // the ladder must not run five times over it.
            throw RcdpFailure(error)
        }
        guard let secret = ComputerViewTicket.extractTicket(from: ticket.viewUrl) else { throw RcdpFailure.ended }
        viewId = ticket.viewId
        envTicket = secret
        ttlSecs = max(ticket.ttlSecs, 30)
        Self.log.debug("view minted for \(self.sandbox, privacy: .public) in \(ticket.mode, privacy: .public)")
    }

    private func renewView(_ mine: Int) async throws {
        guard let api, let viewId else { throw RcdpFailure.ended }
        let reply: RcdpTicketReply
        do {
            reply = try await api.computerViewTicket(viewId, sandbox: sandbox, mode: mode)
        } catch let error as APIError {
            throw RcdpFailure(error)
        }
        guard mine == generation, !reply.ticket.isEmpty else { throw RcdpFailure.ended }
        envTicket = reply.ticket
        mode = reply.mode
        ttlSecs = max(reply.ttlSecs ?? ttlSecs, 30)
    }

    /// Cua's display to stream: one screen per sandbox today, so the first id — and "" for a sandbox that
    /// names none, where the space picks its own.
    private func listTargets(_ mine: Int) async throws -> String {
        guard let api, let viewId else { throw RcdpFailure.ended }
        let bytes = try await api.computerGrpc(viewId: viewId, ticket: envTicket, service: "StreamService",
                                               method: "ListTargets", message: RcdpStream.listTargetsRequest)
        guard mine == generation else { throw RcdpFailure.ended }
        return RcdpStream.listTargetsDisplayIds(bytes).first ?? ""
    }

    private func openMedia(_ mine: Int, display: String) async throws {
        guard let api, let viewId else { throw RcdpFailure.ended }
        let request = RcdpStream.openMediaRequest(driving: driving, displayId: display)
        let bytes = try await api.computerGrpc(viewId: viewId, ticket: envTicket, service: "StreamService",
                                               method: "OpenMedia", message: request.bytes)
        guard mine == generation else { throw RcdpFailure.ended }
        guard let reply = RcdpOpenMediaResponse(bytes: bytes), !reply.mediaSessionId.isEmpty else {
            throw RcdpFailure.refused("Cua opened no media session.")
        }
        mediaSessionId = reply.mediaSessionId
        socketPath = reply.socketPath(fallbackTicket: reply.ticket.isEmpty ? envTicket : reply.ticket)
        sequencer = RcdpInputSequencer()
        if reply.geometry.widthPx > 0, reply.geometry.heightPx > 0 {
            contentSize = CGSize(width: reply.geometry.widthPx, height: reply.geometry.heightPx)
        }
        if let codec = reply.codec { codecLabel = Self.label(codec: codec) }
        if reply.audio.sampleRateHz > 0 {
            audioRate = reply.audio.sampleRateHz
            audioChannels = max(reply.audio.channels, 1)
        }
        Self.log.debug("media session \(self.mediaSessionId, privacy: .public) opened")
    }

    /// `wss://host/base/v1/computer/view/<id>/media?ticket=…`.
    nonisolated static func socketURL(base: URL, viewId: String, path: String) -> URL? {
        guard var components = URLComponents(url: base, resolvingAgainstBaseURL: false),
              let scheme = components.scheme?.lowercased() else { return nil }
        switch scheme {
        case "https": components.scheme = "wss"
        case "http": components.scheme = "ws"
        default: return nil
        }
        let trimmed = path.hasPrefix("/") ? path : "/\(path)"
        let (onlyPath, query) = APIClient.splitQuery(trimmed)
        let basePath = components.percentEncodedPath.hasSuffix("/") ? String(components.percentEncodedPath.dropLast()) : components.percentEncodedPath
        components.percentEncodedPath = basePath + ComputerViewTicket.basePath(viewId: viewId) + onlyPath
        components.queryItems = query.isEmpty ? nil : query
        return components.url
    }

    /// Some builds answer a path the proxy will not serve; the view's own `/media` always works — with the
    /// query the answer carried, since that is where the media ticket rides.
    nonisolated static func mediaPath(_ path: String) -> String {
        guard !path.hasPrefix("/media") else { return path }
        guard let split = path.firstIndex(of: "?") else { return "/media" }
        return "/media" + path[split...]
    }

    private func connectSocket(_ mine: Int) {
        guard let api, let viewId else { return }
        let path = Self.mediaPath(socketPath)
        guard let url = Self.socketURL(base: api.client.baseURL, viewId: viewId, path: path) else {
            failed(reason: "the media URL of this view is not usable", ended: false)
            return
        }
        let session = URLSession(configuration: .default, delegate: RcdpSocketDelegate(owner: self, generation: mine),
                                 delegateQueue: nil)
        let task = session.webSocketTask(with: url, protocols: ["rcdp.v2"])
        task.maximumMessageSize = 4 << 20
        urlSession = session
        socket = task
        task.resume()
        receiveJob = Task { [weak self] in await self?.receive(task, generation: mine) }
    }

    private func receive(_ task: URLSessionWebSocketTask, generation mine: Int) async {
        while !Task.isCancelled {
            do {
                let message = try await task.receive()
                guard mine == generation else { return }
                switch message {
                case let .data(data): handleBinary(data)
                case let .string(text): handleText(RcdpEnvelope.parse(text: text))
                @unknown default: break
                }
            } catch {
                failed(generation: mine, reason: "the stream failed", ended: false)
                return
            }
        }
    }

    // MARK: The picture and the sound

    /// One binary frame off the socket. `ComputerViewTests` drives the picture path through here, since only
    /// the receive loop used to reach it.
    func handleBinary(_ data: Data) {
        switch RcdpFrames.parse(data) {
        case let .video(frame): routeVideo(frame)
        case let .audio(packet): routeAudio(packet)
        case .none: Self.log.debug("rcdp: a binary frame that is neither video nor audio")
        }
    }

    private func routeVideo(_ frame: RcdpVideoFrame) {
        // An ack for every frame, whatever else becomes of it: it is her screen's flow control.
        send(RcdpEnvelope.text(type: "frame_ack", payload: [
            "session_id": .string(frame.sessionId.isEmpty ? mediaSessionId : frame.sessionId),
            "sequence": .int(frame.sequence),
            "decode_queue": .int(0),
        ]))
        guard frame.sessionId.isEmpty || frame.sessionId == mediaSessionId else { return }
        framesInWindow += 1
        lastFrameAt = Date()
        if frame.widthPx > 0, frame.heightPx > 0 {
            let size = CGSize(width: frame.widthPx, height: frame.heightPx)
            if size != contentSize { contentSize = size }
        }
        codecLabel = Self.label(codec: frame.codec)
        if phase != .live {
            phase = .live
            attempt = 0
            still = nil
            hasPicture = true
            switching = false
        }
        if frame.codecEpoch != epoch {
            epoch = frame.codecEpoch
            awaitingKeyframe = !frame.keyframe
            onPicture?(.reset)
            if awaitingKeyframe { requestKeyframe() }
        }
        switch frame.codec {
        case "h264":
            // Mid-epoch a frame before the next keyframe would only break the picture — and the keyframe ends
            // that wait before the guard can refuse the very frame that rescues the stream.
            if frame.keyframe { awaitingKeyframe = false }
            guard !awaitingKeyframe else { return }
            onPicture?(.video(frame))
        case "png", "bgra":
            awaitingKeyframe = false
            guard let image = image(from: frame) else { return }
            onPicture?(.still(image))
        default:
            break
        }
    }

    private func image(from frame: RcdpVideoFrame) -> UIImage? {
        let data = Data(frame.payload)
        guard frame.widthPx > 0, frame.heightPx > 0, frame.codec == "bgra" else { return UIImage(data: data) }
        return Self.image(bgra: data, width: frame.widthPx, height: frame.heightPx)
    }

    /// BGRA bytes (what a sandbox that cannot encode H.264 sends) to an image.
    nonisolated static func image(bgra: Data, width: Int, height: Int) -> UIImage? {
        guard width > 0, height > 0, bgra.count >= width * height * 4,
              let provider = CGDataProvider(data: bgra as CFData),
              let space = CGColorSpace(name: CGColorSpace.sRGB),
              let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                                  bytesPerRow: width * 4, space: space,
                                  bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue
                                      | CGBitmapInfo.byteOrder32Little.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
        else { return nil }
        return UIImage(cgImage: image)
    }

    nonisolated static func label(codec: RcdpMediaCodec) -> String {
        switch codec {
        case .h264: return "H.264"
        case .bgra: return "BGRA"
        case .png: return "PNG"
        }
    }

    nonisolated static func label(codec: String) -> String {
        switch codec {
        case "h264": return "H.264"
        case "bgra": return "BGRA"
        case "png": return "PNG"
        default: return codec.uppercased()
        }
    }

    private func routeAudio(_ packet: RcdpAudioPacket) {
        guard !muted, !packet.pcm.isEmpty, audioRate > 0 else { return }
        if audio == nil { audio = RcdpAudioPlayer() }
        audio?.enqueue(packet.pcm, rate: audioRate, channels: max(audioChannels, 1))
    }

    // MARK: The server's text events

    private func handleText(_ event: RcdpEvent?) {
        guard let event else { return }
        switch event.type {
        case "hello":
            if let wire = event.payload["protocol"]?.stringValue, wire != "rcdp.v2" {
                Self.log.notice("the sandbox speaks \(wire, privacy: .public), not rcdp.v2")
            }
        case "session_opened":
            mediaSessionId = event.payload["session_id"]?.stringValue ?? mediaSessionId
            applyGeometry(event.payload)
        case "audio_config":
            audioRate = event.payload["sample_rate_hz"]?.intValue ?? audioRate
            audioChannels = event.payload["channels"]?.intValue ?? audioChannels
        case "lifecycle", "geometry_changed":
            let state = event.payload["state"]?.stringValue ?? event.payload["event"]?.stringValue ?? event.type
            switch state {
            case "closed": failed(generation: generation, reason: "the view closed", ended: true)
            case "resumed": requestKeyframe()
            default: applyGeometry(event.payload)
            }
        case "error":
            let code = event.payload["code"]?.stringValue ?? ""
            switch code {
            case "input_sequence_gap":
                sequencer.resync(expected: event.payload["expected_sequence"]?.intValue ?? 0)
            case "view_ended", "session_closed", "media_closed", "ticket_expired":
                failed(generation: generation, reason: code, ended: true)
            default:
                Self.log.notice("rcdp error \(code, privacy: .public)")
            }
        default:
            break
        }
    }

    /// `width_px`/`height_px`, straight or under a `geometry` object: both shapes come from the sandbox.
    private func applyGeometry(_ payload: RcdpJSON.Object) {
        let box = payload["geometry"]?.objectValue ?? payload
        guard let width = box["width_px"]?.intValue, let height = box["height_px"]?.intValue, width > 0, height > 0 else { return }
        let size = CGSize(width: width, height: height)
        guard size != contentSize else { return }
        contentSize = size
        // A screen that changed size is one the decoder has to be told about.
        onPicture?(.reset)
        requestKeyframe()
    }

    // MARK: Input (only while she is not in the way)

    /// A pointer event at `point`, which is 0…1 of her screen (`RcdpGeometry` maps a touch there).
    func pointer(_ phase: RcdpPointerPhase, button: RcdpPointerButton? = nil, at point: CGPoint) {
        guard driving else { return }
        var event: RcdpJSON.Object = [
            "kind": .string("pointer"),
            "phase": .string(phase.rawValue),
            "x_normalized": .double(Double(point.x)),
            "y_normalized": .double(Double(point.y)),
            "modifiers": .array([]),
        ]
        event["button"] = button.map { RcdpJSON.string($0.rawValue) } ?? .null
        send(events: [event])
    }

    /// A two-finger scroll at `point`; the deltas are points of her screen, right and down positive.
    func scroll(at point: CGPoint, dx: CGFloat, dy: CGFloat) {
        guard driving else { return }
        send(events: [[
            "kind": .string("scroll"),
            "x_normalized": .double(Double(point.x)),
            "y_normalized": .double(Double(point.y)),
            "delta_x": .double(Double(dx)),
            "delta_y": .double(Double(dy)),
            "phase": .string("none"),
            "momentum_phase": .string("none"),
            "precise": .bool(true),
        ]])
    }

    /// One key, by the name Cua reads (`escape`, `tab`, `return`, `a`, …).
    func key(_ name: String, down: Bool, modifiers: [String] = []) {
        guard driving, !name.isEmpty else { return }
        send(events: [[
            "kind": .string("key"),
            "key": .string(name),
            "state": .string(down ? "down" : "up"),
            "modifiers": .array(modifiers.map { RcdpJSON.string($0) }),
            "repeat": .bool(false),
        ]])
    }

    /// A finished piece of typing: the software keyboard's commits, one burst at a time.
    func text(_ commit: String) {
        guard driving, !commit.isEmpty else { return }
        send(events: [["kind": .string("text_commit"), "text": .string(commit)]])
    }

    func nav(_ nav: RcdpAndroidNav) {
        key(nav.key, down: true)
        key(nav.key, down: false)
    }

    func requestKeyframe() {
        guard !mediaSessionId.isEmpty else { return }
        send(RcdpEnvelope.text(type: "request_keyframe", payload: ["session_id": .string(mediaSessionId)]))
    }

    private func send(events: [RcdpJSON.Object]) {
        guard driving, !events.isEmpty else { return }
        let first = sequencer.reserve(events.count)
        guard let socket else {
            fallback(events)
            return
        }
        socket.send(.string(RcdpEnvelope.text(type: "interactive_input", payload: [
            "session_id": .string(mediaSessionId),
            "first_sequence": .int(first),
            "events": .array(events.map { RcdpJSON.object($0) }),
        ]))) { _ in }
    }

    private func send(_ text: String) {
        socket?.send(.string(text)) { _ in }
    }

    /// The socket is not up while the lease is ours: the web plugin's route takes the same events — one batch
    /// at a time, so a `down` can never overtake the `up` that belongs to it.
    private func fallback(_ events: [RcdpJSON.Object]) {
        guard driving, api != nil else { return }
        let translated = events.compactMap(Self.httpEvent)
        guard !translated.isEmpty else { return }
        guard pendingInput.count < Self.maxInputBatches else {
            Self.log.notice("rcdp: too much input waits for the HTTP route; this batch is dropped")
            return
        }
        pendingInput.append((sandbox, translated))
        guard inputJob == nil else { return }
        inputJob = Task { [weak self] in await self?.drainInput() }
    }

    private func drainInput() async {
        while !Task.isCancelled, let batch = pendingInput.first {
            pendingInput.removeFirst()
            if let api { await api.computerInput(batch.sandbox, events: batch.events) }
        }
        // A cancelled run stops at the next check: its handle belongs to whoever took the queue over.
        if !Task.isCancelled { inputJob = nil }
    }

    /// One `rcdp.v2` event → the fallback route's shape: 0…10000 pixels, the modifiers' other names, and
    /// no pointer move at all (that route has no move, and dragging her cursor once per step is worse
    /// than not dragging it).
    private nonisolated static func httpEvent(_ event: RcdpJSON.Object) -> RcdpJSON.Object? {
        guard let kind = event["kind"]?.stringValue else { return nil }
        let x = Int(((event["x_normalized"]?.doubleValue ?? 0) * 10_000).rounded())
        let y = Int(((event["y_normalized"]?.doubleValue ?? 0) * 10_000).rounded())
        switch kind {
        case "pointer":
            let phase = event["phase"]?.stringValue ?? ""
            guard phase == "down" || phase == "up" || phase == "cancel" else { return nil }
            return ["kind": .string(phase == "cancel" ? "up" : phase), "x": .int(x), "y": .int(y),
                    "button": .string(event["button"]?.stringValue ?? "left")]
        case "scroll":
            let dy = event["delta_y"]?.doubleValue ?? 0
            guard dy != 0 else { return nil }
            return ["kind": .string("scroll"), "x": .int(x), "y": .int(y),
                    "direction": .string(dy > 0 ? "down" : "up"),
                    "amount": .int(min(max(Int(abs(dy) / 30), 1), 20))]
        case "key":
            guard let key = event["key"]?.stringValue else { return nil }
            let modifiers = (event["modifiers"]?.arrayValue ?? []).compactMap { name -> String? in
                switch name.stringValue {
                case "control": return "ctrl"
                case "meta": return "super"
                default: return name.stringValue
                }
            }
            return ["kind": .string("key"), "key": .string(key), "modifiers": .array(modifiers.map { RcdpJSON.string($0) })]
        case "text_commit":
            guard let text = event["text"]?.stringValue else { return nil }
            return ["kind": .string("type"), "text": .string(text)]
        default:
            return nil
        }
    }

    // MARK: The clipboard (only while we drive)

    /// Her clipboard into the phone's.
    func pullClipboard() async {
        guard driving, let api, let viewId else { return }
        let bytes: [UInt8]
        do {
            bytes = try await api.computerGrpc(viewId: viewId, ticket: envTicket, service: "ComputerService",
                                               method: "GetClipboard", message: RcdpStream.getClipboardRequest)
        } catch {
            note = String(localized: "Her clipboard is not reachable right now.")
            return
        }
        guard let reply = RcdpGetClipboardResponse(bytes: bytes) else {
            note = String(localized: "Her clipboard came back unreadable.")
            return
        }
        guard !reply.content.isEmpty else {
            note = String(localized: "Her clipboard is empty.")
            return
        }
        if !reply.content.text.isEmpty {
            UIPasteboard.general.string = reply.content.text
            note = String(localized: "Copied to your phone.")
        } else if let image = UIImage(data: Data(reply.content.imagePng)) {
            UIPasteboard.general.image = image
            note = String(localized: "Copied her picture.")
        } else {
            note = String(localized: "Her clipboard came back unreadable.")
        }
    }

    /// The phone's clipboard into hers.
    func pushClipboard() async {
        guard driving, let api, let viewId else { return }
        guard let text = UIPasteboard.general.string, !text.isEmpty else {
            note = String(localized: "Nothing to send: your clipboard is empty.")
            return
        }
        var content = RcdpClipboardContent()
        content.text = text
        do {
            let bytes = try await api.computerGrpc(viewId: viewId, ticket: envTicket, service: "ComputerService",
                                                   method: "SetClipboard", message: RcdpStream.setClipboardRequest(content))
            _ = RcdpStream.setClipboardResponseGeneration(bytes)
            note = String(localized: "Sent to her clipboard.")
        } catch {
            note = String(localized: "Her clipboard is not reachable right now.")
        }
    }

    // MARK: The watchdogs

    /// Once a second: her frame rate, and the two cases where a stream is alive but says nothing.
    private func startPump(_ mine: Int) {
        pumpJob?.cancel()
        pumpJob = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled, let self, mine == self.generation else { return }
                self.tick()
            }
        }
    }

    private func tick() {
        let now = Date()
        if now.timeIntervalSince(windowStart) >= 1 {
            fps = framesInWindow
            framesInWindow = 0
            windowStart = now
        }
        switch phase {
        case .live:
            let quiet = now.timeIntervalSince(lastFrameAt)
            if quiet > Self.stallTimeout {
                failed(reason: "the picture stopped", ended: false)
            } else if quiet > Self.quietAfter, now.timeIntervalSince(askedQuietAt) > Self.quietAfter {
                askedQuietAt = now
                requestKeyframe()
            }
        case .connecting, .reconnecting:
            if now.timeIntervalSince(openedAt) > Self.connectTimeout { failed(reason: "her screen did not answer", ended: false) }
        case .idle, .failed:
            break
        }
    }

    private func failed(generation mine: Int, reason: String, ended: Bool) {
        guard mine == generation else { return }
        failed(reason: reason, ended: ended)
    }

    /// Back off and try again; the fifth failure gives up and the screen shows Try again.
    private func failed(reason: String, ended: Bool) {
        guard retryJob == nil, phase != .idle else { return }
        if ended {
            viewId = nil
            envTicket = ""
        }
        generation &+= 1
        closeSocket()
        switching = false
        attempt += 1
        guard attempt <= Self.delays.count else {
            fps = 0
            phase = .failed(String(localized: "Her screen didn't load."))
            fetchStill()
            return
        }
        fps = 0
        phase = .reconnecting
        let delay = Self.delays[attempt - 1]
        Self.log.debug("rcdp: \(reason, privacy: .public); try #\(self.attempt) in \(Int(delay), privacy: .public)s")
        retryJob = Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled, let self else { return }
            self.retryJob = nil
            self.open(fresh: ended || self.viewId == nil)
        }
    }

    /// The view must outlive its ticket: renewed a minute early, for as long as it runs.
    private func scheduleRenewal() {
        renewJob?.cancel()
        let wait = max(TimeInterval(ttlSecs - Self.ticketEarlySecs), 30)
        renewJob = Task { [weak self] in
            try? await Task.sleep(for: .seconds(wait))
            guard !Task.isCancelled, let self, self.phase != .idle else { return }
            self.renewJob = nil
            self.renewNow()
        }
    }

    /// A renewal that fails is a view about to end: the same backoff as a dropped socket.
    private func renewNow() {
        let mine = generation
        Task { [weak self] in
            guard let self else { return }
            do {
                try await self.renewView(mine)
                guard mine == self.generation else { return }
                self.scheduleRenewal()
            } catch let failure as RcdpFailure {
                guard mine == self.generation else { return }
                self.failed(reason: failure.text, ended: failure.isEnded)
            } catch {
                guard mine == self.generation else { return }
                self.failed(reason: String(describing: error), ended: false)
            }
        }
    }

    /// Her screen as one PNG while there is no stream (the viewer shows it under its overlay).
    private func fetchStill() {
        guard let api, !sandbox.isEmpty, phase != .live else { return }
        let sandbox = self.sandbox
        let mine = generation
        Task { [weak self] in
            guard let image = await api.computerScreenshot(sandbox) else { return }
            // She may have started streaming (or this attempt may be gone) while the screenshot was in flight:
            // only a screen with no live picture of its own takes the poster, and it has to actually reach it.
            guard let self, mine == self.generation, self.phase != .live else { return }
            self.still = image
            self.onPicture?(.still(image))
        }
    }

    private func stopMedia() {
        guard let api, let viewId, !mediaSessionId.isEmpty, !envTicket.isEmpty else { return }
        let session = mediaSessionId
        let ticket = envTicket
        mediaSessionId = ""
        Task {
            _ = try? await api.computerGrpc(viewId: viewId, ticket: ticket, service: "StreamService",
                                            method: "CloseMedia", message: RcdpStream.closeMediaRequest(sessionId: session))
        }
    }

    private func cancelJobs() {
        renewJob?.cancel()
        renewJob = nil
        pumpJob?.cancel()
        pumpJob = nil
        receiveJob?.cancel()
        receiveJob = nil
    }

    private func closeSocket() {
        guard socket != nil || urlSession != nil else { return }
        receiveJob?.cancel()
        receiveJob = nil
        socket?.cancel(with: .goingAway, reason: nil)
        socket = nil
        urlSession?.invalidateAndCancel()
        urlSession = nil
        audio?.stop()
        sequencer = RcdpInputSequencer()
    }
}

/// URLSession's socket callbacks, forwarded to the main actor (the shape `VoiceSocket` uses).
private final class RcdpSocketDelegate: NSObject, URLSessionWebSocketDelegate, @unchecked Sendable {
    weak var owner: RcdpSession?
    let generation: Int

    init(owner: RcdpSession, generation: Int) {
        self.owner = owner
        self.generation = generation
    }

    func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocol: String?) {
        let generation = generation
        Task { @MainActor [owner] in owner?.socketOpened(generation: generation) }
    }

    func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didCloseWith closeCode: URLSessionWebSocketTask.CloseCode,
                    reason: Data?) {
        let generation = generation
        Task { @MainActor [owner] in owner?.socketDropped(generation: generation, reason: "the server closed the stream") }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard error != nil else { return }
        let generation = generation
        Task { @MainActor [owner] in owner?.socketDropped(generation: generation, reason: "the connection failed") }
    }
}

extension RcdpSession {
    /// The stream is up; the picture is what says `live`.
    func socketOpened(generation: Int) {
        guard generation == self.generation, case .connecting = phase else { return }
        Self.log.debug("rcdp socket open")
    }

    func socketDropped(generation: Int, reason: String) {
        guard generation == self.generation else { return }
        failed(reason: reason, ended: false)
    }
}

/// Plays the sandbox's PCM (s16le, interleaved) as it arrives: one player node, buffers back to back.
@MainActor
final class RcdpAudioPlayer {
    private let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    private var format: AVAudioFormat?
    private var rate = 0
    private var channels = 1
    private var attached = false

    func enqueue(_ pcm: [UInt8], rate: Int, channels: Int) {
        guard rate > 0, (1...2).contains(channels), !pcm.isEmpty else { return }
        if format == nil || self.rate != rate || self.channels != channels, !start(rate: rate, channels: channels) { return }
        guard let format else { return }
        let frames = pcm.count / (2 * channels)
        guard frames > 0, let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames)),
              let channel = buffer.int16ChannelData?.pointee
        else { return }
        pcm.withUnsafeBytes { raw in _ = memcpy(channel, raw.baseAddress!, frames * 2 * channels) }
        buffer.frameLength = AVAudioFrameCount(frames)
        node.scheduleBuffer(buffer, at: nil)
    }

    func stop() {
        guard attached else { return }
        node.stop()
        if engine.isRunning { engine.stop() }
        format = nil
    }

    /// The engine follows the sandbox's negotiation (mono, stereo, and the rate it answered with).
    private func start(rate: Int, channels: Int) -> Bool {
        guard let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: Double(rate),
                                         channels: AVAudioChannelCount(channels), interleaved: true) else { return false }
        if !attached {
            engine.attach(node)
            attached = true
        }
        engine.disconnectNodeOutput(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
        self.format = format
        self.rate = rate
        self.channels = channels
        node.play()
        do {
            try engine.start()
            return true
        } catch {
            self.format = nil
            return false
        }
    }
}
