import CoreGraphics
import Foundation

// The wire formats of Lucina's live screen, with no dependency on UIKit, URLSession or a protobuf
// runtime, so every byte rule here is unit-testable (`SecretaryTests/ComputerViewTests.swift`):
//
// - a minimal JSON and protobuf codec for the handful of `cua.env.v1` messages this client reads or
//   writes, plus the gRPC-web wrapper those unary calls travel in;
// - the `rcdp.v2` WebSocket envelope: the binary video and audio packets, and the JSON text frames
//   (server events in, input out);
// - H.264 Annex-B bitstream surgery (start codes → NALUs → the AVCC form and the SPS/PPS pair
//   `CMVideoFormatDescriptionCreateFromH264ParameterSets` needs);
// - the view ticket hidden in the fragment of the minted viewer URL, and the geometry that turns a
//   touch on the iPhone into a normalized point on her screen.
//
// Field numbers come from `cua/env/v1/stream.proto` and `cua/env/v1/computer.proto` as the running
// `cua-spacesd` reports them. `crates/lucina-server/src/cua_wire.rs` is the Rust twin of the same
// protobuf and gRPC-web rules.

// MARK: - Bytes

enum RcdpBytes {
    /// `count` big-endian bytes at `at` (1…8), or nil when they are not there.
    static func be(_ bytes: [UInt8], _ at: Int, _ count: Int) -> Int? {
        guard count >= 1, count <= 8, at >= 0, at + count <= bytes.count else { return nil }
        var value = 0
        for offset in 0..<count { value = (value << 8) | Int(bytes[at + offset]) }
        return value
    }

    static func be32(_ value: Int) -> [UInt8] {
        [UInt8((value >> 24) & 0xff), UInt8((value >> 16) & 0xff), UInt8((value >> 8) & 0xff), UInt8(value & 0xff)]
    }
}

// MARK: - JSON

/// A JSON value that can cross an isolation boundary (the socket decodes off the main actor, the UI
/// reads on it). Both directions are written here rather than through `JSONSerialization`, so a
/// `true` never arrives as `1` and a `false` never vanishes from a payload.
enum RcdpJSON: Sendable, Equatable {
    case string(String)
    case int(Int)
    case double(Double)
    case bool(Bool)
    case null
    case array([RcdpJSON])
    case object([String: RcdpJSON])

    typealias Object = [String: RcdpJSON]

    var stringValue: String? { if case let .string(v) = self { return v }; return nil }
    var boolValue: Bool? { if case let .bool(v) = self { return v }; return nil }
    var arrayValue: [RcdpJSON]? { if case let .array(v) = self { return v }; return nil }
    var objectValue: Object? { if case let .object(v) = self { return v }; return nil }

    /// A JSON number of either shape, and a `Bool` for the flags some fields still write as 0/1.
    var intValue: Int? {
        switch self {
        case let .int(v): return v
        case let .double(v): return abs(v) <= 9e18 ? Int(v) : nil
        case let .bool(v): return v ? 1 : 0
        default: return nil
        }
    }

    var doubleValue: Double? {
        switch self {
        case let .int(v): return Double(v)
        case let .double(v): return v
        default: return nil
        }
    }

    subscript(_ key: String) -> RcdpJSON? { objectValue?[key] }

    // MARK: Writing

    static func write(_ object: Object) -> String {
        var out = "{"
        for (index, pair) in object.sorted(by: { $0.key < $1.key }).enumerated() {
            if index > 0 { out += "," }
            out += escaped(pair.key) + ":" + write(pair.value)
        }
        return out + "}"
    }

    static func write(_ value: RcdpJSON) -> String {
        switch value {
        case let .string(v): return escaped(v)
        case let .int(v): return String(v)
        case let .double(v): return v == v.rounded() && abs(v) < 1e15 ? String(Int(v)) : String(v)
        case let .bool(v): return v ? "true" : "false"
        case .null: return "null"
        case let .array(v): return "[" + v.map(write).joined(separator: ",") + "]"
        case let .object(v): return write(v)
        }
    }

    private static func escaped(_ text: String) -> String {
        var out = "\""
        for scalar in text.unicodeScalars {
            switch scalar {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\r": out += "\\r"
            case "\t": out += "\\t"
            default:
                if scalar.value < 0x20 { out += String(format: "\\u%04x", scalar.value) } else { out.unicodeScalars.append(scalar) }
            }
        }
        return out + "\""
    }

    // MARK: Reading

    /// A strict recursive-descent reader: no trailing garbage, no NaN, bounded nesting (a frame from
    /// a confused server must not be able to overflow the stack).
    struct Reader {
        private let scalars: [Unicode.Scalar]
        private var at = 0
        private var depth = 0
        private static let maxDepth = 64

        init(_ text: String) { scalars = Array(text.unicodeScalars) }

        static func read(_ text: String) -> RcdpJSON? {
            var reader = Reader(text)
            guard let value = reader.value(), reader.finish() else { return nil }
            return value
        }

        private mutating func finish() -> Bool {
            spaces()
            return at == scalars.count
        }

        private mutating func spaces() {
            while at < scalars.count, " \t\n\r".unicodeScalars.contains(scalars[at]) { at += 1 }
        }

        private mutating func value() -> RcdpJSON? {
            spaces()
            guard at < scalars.count else { return nil }
            depth += 1
            defer { depth -= 1 }
            if depth > Self.maxDepth { return nil }
            switch scalars[at] {
            case "{": return object()
            case "[": return array()
            case "\"": return string().map { RcdpJSON.string($0) }
            case "t": return literal("true", .bool(true))
            case "f": return literal("false", .bool(false))
            case "n": return literal("null", .null)
            default: return number()
            }
        }

        private mutating func literal(_ text: String, _ value: RcdpJSON) -> RcdpJSON? {
            let needed = Array(text.unicodeScalars)
            guard at + needed.count <= scalars.count else { return nil }
            for (offset, scalar) in needed.enumerated() where scalars[at + offset] != scalar { return nil }
            at += needed.count
            return value
        }

        private mutating func object() -> RcdpJSON? {
            at += 1
            var out = Object()
            spaces()
            if at < scalars.count, scalars[at] == "}" { at += 1; return .object(out) }
            while at < scalars.count {
                spaces()
                guard at < scalars.count, scalars[at] == "\"" else { return nil }
                guard let key = string() else { return nil }
                spaces()
                guard at < scalars.count, scalars[at] == ":" else { return nil }
                at += 1
                guard let value = value() else { return nil }
                out[key] = value
                spaces()
                guard at < scalars.count else { return nil }
                switch scalars[at] {
                case ",": at += 1
                case "}": at += 1; return .object(out)
                default: return nil
                }
            }
            return nil
        }

        private mutating func array() -> RcdpJSON? {
            at += 1
            var out: [RcdpJSON] = []
            spaces()
            if at < scalars.count, scalars[at] == "]" { at += 1; return .array(out) }
            while at < scalars.count {
                guard let value = value() else { return nil }
                out.append(value)
                spaces()
                guard at < scalars.count else { return nil }
                switch scalars[at] {
                case ",": at += 1
                case "]": at += 1; return .array(out)
                default: return nil
                }
            }
            return nil
        }

        private mutating func string() -> String? {
            guard at < scalars.count, scalars[at] == "\"" else { return nil }
            at += 1
            var out = ""
            while at < scalars.count {
                let scalar = scalars[at]
                at += 1
                if scalar == "\"" { return out }
                guard scalar == "\\" else { out.unicodeScalars.append(scalar); continue }
                guard at < scalars.count else { return nil }
                let code = scalars[at]
                at += 1
                switch code {
                case "\"": out.append("\"")
                case "\\": out.append("\\")
                case "/": out.append("/")
                case "b": out.append("\u{08}")
                case "f": out.append("\u{0c}")
                case "n": out.append("\n")
                case "r": out.append("\r")
                case "t": out.append("\t")
                case "u":
                    guard let unit = hex4() else { return nil }
                    if unit & 0xfc00 == 0xd800, at + 1 < scalars.count, scalars[at] == "\\", scalars[at + 1] == "u" {
                        at += 2
                        guard let low = hex4(), low & 0xfc00 == 0xdc00,
                              let combined = Unicode.Scalar(0x1_0000 + (UInt32(unit & 0x3ff) << 10) + UInt32(low & 0x3ff)) else { return nil }
                        out.unicodeScalars.append(combined)
                    } else if unit & 0xfc00 == 0xd800 || unit & 0xfc00 == 0xdc00 {
                        return nil  // a lone surrogate is not valid JSON text
                    } else if let scalar = Unicode.Scalar(UInt32(unit)) {
                        out.unicodeScalars.append(scalar)
                    } else {
                        return nil
                    }
                default: return nil
                }
            }
            return nil
        }

        /// Four hex digits as UTF-16; a non-BMP character arrives as a surrogate pair, handled by the
        /// caller.
        private mutating func hex4() -> UInt16? {
            guard at + 4 <= scalars.count else { return nil }
            var value: UInt16 = 0
            for offset in 0..<4 {
                guard let digit = hexDigit(scalars[at + offset]) else { return nil }
                value = value << 4 | digit
            }
            at += 4
            return value
        }

        private func hexDigit(_ scalar: Unicode.Scalar) -> UInt16? {
            switch scalar {
            case "0"..."9": return UInt16(scalar.value - 48)
            case "a"..."f": return UInt16(scalar.value - 97 + 10)
            case "A"..."F": return UInt16(scalar.value - 65 + 10)
            default: return nil
            }
        }

        private mutating func number() -> RcdpJSON? {
            let start = at
            if at < scalars.count, scalars[at] == "-" { at += 1 }
            var isDouble = false
            while at < scalars.count, isDigit(scalars[at]) { at += 1 }
            if at < scalars.count, scalars[at] == "." {
                isDouble = true
                at += 1
                while at < scalars.count, isDigit(scalars[at]) { at += 1 }
            }
            if at < scalars.count, scalars[at] == "e" || scalars[at] == "E" {
                isDouble = true
                at += 1
                if at < scalars.count, scalars[at] == "+" || scalars[at] == "-" { at += 1 }
                while at < scalars.count, isDigit(scalars[at]) { at += 1 }
            }
            guard at > start else { return nil }
            let text = String(String.UnicodeScalarView(scalars[start..<at]))
            if !isDouble, let value = Int(text) { return .int(value) }
            guard let value = Double(text) else { return nil }
            return isDouble ? .double(value) : .int(Int(value))
        }

        private func isDigit(_ scalar: Unicode.Scalar) -> Bool { scalar.value >= 48 && scalar.value <= 57 }
    }

    static func parse(_ text: String) -> RcdpJSON? { Reader.read(text) }
}

// MARK: - Protobuf

/// Just enough of the protobuf wire format for the `cua.env.v1` messages this client uses. Unknown
/// fields are kept and skipped, so a newer `cua-spacesd` still decodes.
enum Proto {
    enum Wire: Int, Sendable {
        case varint = 0
        case fixed64 = 1
        case len = 2
        case fixed32 = 5
    }

    struct Entry: Sendable, Equatable {
        let number: Int
        let wire: Wire
        /// The decoded value of a varint field; nil for the others.
        let varint: Int?
        /// The payload of a length-delimited field; empty for the others.
        let bytes: [UInt8]
    }

    /// Every field in order, or nil if the bytes are not a well-formed message.
    static func entries(_ bytes: [UInt8]) -> [Entry]? {
        var out: [Entry] = []
        var at = 0
        while at < bytes.count {
            guard let key = readVarint(bytes, &at) else { return nil }
            guard let kind = Wire(rawValue: Int(key & 7)) else { return nil }
            let number = Int(key >> 3)
            guard number > 0 else { return nil }
            switch kind {
            case .varint:
                guard let value = readVarint(bytes, &at) else { return nil }
                out.append(Entry(number: number, wire: .varint, varint: value > UInt64(Int.max) ? nil : Int(value), bytes: []))
            case .fixed64:
                guard at + 8 <= bytes.count else { return nil }
                out.append(Entry(number: number, wire: .fixed64, varint: nil, bytes: Array(bytes[at..<(at + 8)])))
                at += 8
            case .fixed32:
                guard at + 4 <= bytes.count else { return nil }
                out.append(Entry(number: number, wire: .fixed32, varint: nil, bytes: Array(bytes[at..<(at + 4)])))
                at += 4
            case .len:
                guard let length = readVarint(bytes, &at), length <= UInt64(bytes.count - at) else { return nil }
                let end = at + Int(length)
                out.append(Entry(number: number, wire: .len, varint: nil, bytes: Array(bytes[at..<end])))
                at = end
            }
        }
        return out
    }

    static func varint(_ bytes: [UInt8], _ number: Int) -> Int? {
        guard let entries = entries(bytes) else { return nil }
        return entries.last { $0.number == number && $0.wire == .varint }?.varint
    }

    static func len(_ bytes: [UInt8], _ number: Int) -> [UInt8]? {
        guard let entries = entries(bytes) else { return nil }
        return entries.last { $0.number == number && $0.wire == .len }?.bytes
    }

    /// Every entry of a repeated length-delimited (message, string or bytes) field, in order.
    static func lens(_ bytes: [UInt8], _ number: Int) -> [[UInt8]] {
        entries(bytes)?.filter { $0.number == number && $0.wire == .len }.map(\.bytes) ?? []
    }

    /// Every varint of a repeated field, whether the writer packed them into one length-delimited
    /// run (proto3's default) or wrote one entry each.
    static func varints(_ bytes: [UInt8], _ number: Int) -> [Int] {
        guard let entries = entries(bytes) else { return [] }
        var out: [Int] = []
        for entry in entries where entry.number == number {
            switch entry.wire {
            case .varint:
                if let value = entry.varint { out.append(value) }
            case .len:
                var at = 0
                while at < entry.bytes.count, let value = readVarint(entry.bytes, &at) {
                    out.append(value > UInt64(Int.max) ? Int.max : Int(value))
                }
            default:
                break
            }
        }
        return out
    }

    /// A string field; bytes that are not valid UTF-8 read as empty.
    static func string(_ bytes: [UInt8], _ number: Int) -> String? {
        guard let raw = len(bytes, number) else { return nil }
        return String(bytes: raw, encoding: .utf8)
    }

    static func readVarint(_ bytes: [UInt8], _ at: inout Int) -> UInt64? {
        var value: UInt64 = 0
        for shift in 0..<10 {
            guard at < bytes.count else { return nil }
            let byte = bytes[at]
            at += 1
            value |= UInt64(byte & 0x7f) << (7 * shift)
            if byte & 0x80 == 0 { return value }
        }
        return nil
    }

    static func putVarint(_ out: inout [UInt8], _ value: UInt64) {
        var v = value
        while v >= 0x80 {
            out.append(UInt8(v & 0x7f) | 0x80)
            v >>= 7
        }
        out.append(UInt8(v))
    }

    static func putVarintField(_ out: inout [UInt8], _ number: Int, _ value: Int) {
        putVarint(&out, UInt64(max(0, number)) << 3)
        putVarint(&out, UInt64(max(0, value)))
    }

    static func putLen(_ out: inout [UInt8], _ number: Int, _ bytes: [UInt8]) {
        putVarint(&out, UInt64(max(0, number)) << 3 | 2)
        putVarint(&out, UInt64(bytes.count))
        out.append(contentsOf: bytes)
    }

    static func putString(_ out: inout [UInt8], _ number: Int, _ text: String) {
        putLen(&out, number, Array(text.utf8))
    }

    static func putBool(_ out: inout [UInt8], _ number: Int, _ value: Bool) {
        putVarintField(&out, number, value ? 1 : 0)
    }
}

// MARK: - cua.env.v1 messages

/// The video codecs this client can decode, as `cua.env.v1` numbers them.
enum RcdpMediaCodec: Int, Sendable, Equatable {
    case h264 = 1
    case bgra = 2
    case png = 3
}

/// What the sandbox lets this view do.
enum RcdpSessionPolicy: Int, Sendable, Equatable {
    case viewOnly = 1
    case allowActivation = 3
}

/// `StreamService/OpenMedia`: what to stream, at what quality, for how long, with what audio.
struct RcdpOpenMediaRequest: Sendable, Equatable {
    var displayId: String = ""
    var codecs: [RcdpMediaCodec] = [.h264, .png]
    var maxFps: Int = 60
    var maxDimension: Int = 1920
    var policy: RcdpSessionPolicy = .viewOnly
    var ticketTtlSecs: Int = 600
    var audioEnabled: Bool = true
    /// `PCM_S16LE`.
    var audioCodec: Int = 2
    var audioFrameMs: Int = 20

    var bytes: [UInt8] {
        var out: [UInt8] = []
        var target: [UInt8] = []
        Proto.putString(&target, 1, displayId)
        Proto.putLen(&out, 1, target)
        var packed: [UInt8] = []
        for codec in codecs { Proto.putVarint(&packed, UInt64(codec.rawValue)) }
        Proto.putLen(&out, 2, packed)
        Proto.putVarintField(&out, 3, maxFps)
        Proto.putVarintField(&out, 4, maxDimension)
        Proto.putVarintField(&out, 6, policy.rawValue)
        var ttl: [UInt8] = []
        Proto.putVarintField(&ttl, 1, ticketTtlSecs)
        Proto.putLen(&out, 8, ttl)
        var encoding: [UInt8] = []
        Proto.putVarintField(&encoding, 1, audioCodec)
        Proto.putVarintField(&encoding, 7, audioFrameMs)
        var audio: [UInt8] = []
        Proto.putBool(&audio, 1, audioEnabled)
        Proto.putLen(&audio, 3, encoding)
        Proto.putLen(&out, 10, audio)
        return out
    }
}

struct RcdpOpenMediaResponse: Sendable, Equatable {
    struct Geometry: Sendable, Equatable {
        var widthPx: Int = 0
        var heightPx: Int = 0
    }

    struct Audio: Sendable, Equatable {
        var codec: Int = 0
        var sampleRateHz: Int = 0
        var channels: Int = 0
        var frameMs: Int = 0
    }

    let mediaSessionId: String
    let ticket: String
    let wsPath: String
    let codec: RcdpMediaCodec?
    let geometry: Geometry
    let audio: Audio

    /// nil for a body that is not a message at all.
    init?(bytes: [UInt8]) {
        guard Proto.entries(bytes) != nil else { return nil }
        mediaSessionId = Proto.string(bytes, 1) ?? ""
        ticket = Proto.string(bytes, 2) ?? ""
        wsPath = Proto.string(bytes, 4) ?? ""
        codec = Proto.varint(bytes, 6).flatMap(RcdpMediaCodec.init(rawValue:))
        var geometry = Geometry()
        if let shape = Proto.len(Proto.len(bytes, 12) ?? [], 1) {
            geometry.widthPx = Proto.varint(shape, 1) ?? 0
            geometry.heightPx = Proto.varint(shape, 2) ?? 0
        }
        self.geometry = geometry
        var audio = Audio()
        if let encoding = Proto.len(Proto.len(bytes, 14) ?? [], 2) {
            audio.codec = Proto.varint(encoding, 1) ?? 0
            audio.sampleRateHz = Proto.varint(encoding, 2) ?? 0
            audio.channels = Proto.varint(encoding, 3) ?? 0
            audio.frameMs = Proto.varint(encoding, 7) ?? 0
        }
        self.audio = audio
    }

    /// The socket path of the media session: `ws_path` already carries a ticket on some builds.
    func socketPath(fallbackTicket: String) -> String {
        if wsPath.contains("ticket=") || fallbackTicket.isEmpty { return wsPath }
        return wsPath.contains("?") ? "\(wsPath)&ticket=\(fallbackTicket)" : "\(wsPath)?ticket=\(fallbackTicket)"
    }
}

/// `ComputerService/{Get,Set}Clipboard`: text and a PNG, never the file paths Cua also puts there
/// (Lucina rewrites the same message server-side for the same reason).
struct RcdpClipboardContent: Sendable, Equatable {
    var text: String = ""
    var imagePng: [UInt8] = []

    init() {}

    init?(bytes: [UInt8]) {
        guard Proto.entries(bytes) != nil else { return nil }
        text = Proto.string(bytes, 1) ?? ""
        imagePng = Proto.len(bytes, 3) ?? []
    }

    var isEmpty: Bool { text.isEmpty && imagePng.isEmpty }

    var bytes: [UInt8] {
        var out: [UInt8] = []
        if !text.isEmpty { Proto.putString(&out, 1, text) }
        if !imagePng.isEmpty { Proto.putLen(&out, 3, imagePng) }
        return out
    }
}

struct RcdpGetClipboardResponse: Sendable, Equatable {
    let content: RcdpClipboardContent
    let generation: Int

    init?(bytes: [UInt8]) {
        guard let raw = Proto.len(bytes, 1), let content = RcdpClipboardContent(bytes: raw) else { return nil }
        self.content = content
        generation = Proto.varint(bytes, 2) ?? 0
    }
}

enum RcdpStream {
    /// `StreamService/ListTargets` takes nothing (its one field only asks for windows).
    static let listTargetsRequest: [UInt8] = []

    /// The display ids of the answer; a target without one still means "this space".
    static func listTargetsDisplayIds(_ bytes: [UInt8]) -> [String] {
        Proto.lens(bytes, 1).compactMap { target in
            guard let display = Proto.len(target, 1) else { return nil }
            return Proto.string(display, 1) ?? ""
        }
    }

    static func openMediaRequest(driving: Bool, displayId: String = "") -> RcdpOpenMediaRequest {
        var request = RcdpOpenMediaRequest()
        request.displayId = displayId
        request.policy = driving ? .allowActivation : .viewOnly
        return request
    }

    static func closeMediaRequest(sessionId: String) -> [UInt8] {
        var out: [UInt8] = []
        Proto.putString(&out, 1, sessionId)
        return out
    }

    /// `SetClipboardRequest { ClipboardContent content = 1; }`
    static func setClipboardRequest(_ content: RcdpClipboardContent) -> [UInt8] {
        var out: [UInt8] = []
        Proto.putLen(&out, 1, content.bytes)
        return out
    }

    static func setClipboardResponseGeneration(_ bytes: [UInt8]) -> Int? {
        Proto.varint(bytes, 1)
    }

    static let getClipboardRequest: [UInt8] = []
}

// MARK: - gRPC-web

/// gRPC-web over a unary POST: `[flags][u32 be length][bytes]`. The answer is one message frame
/// (flags 0) and an ASCII trailers frame (flags & 0x80); a server that fails before the message
/// answers with trailers only, and puts the status in the HTTP headers instead.
enum GrpcWeb {
    enum Failure: Error, Equatable, Sendable {
        case malformed
        case compressed
        case status(code: Int, message: String)
    }

    static func requestBytes(_ message: [UInt8]) -> Data {
        var out: [UInt8] = [0]
        out.append(contentsOf: RcdpBytes.be32(message.count))
        out.append(contentsOf: message)
        return Data(out)
    }

    static func frame(flags: UInt8, _ bytes: [UInt8]) -> [UInt8] {
        var out: [UInt8] = [flags]
        out.append(contentsOf: RcdpBytes.be32(bytes.count))
        out.append(contentsOf: bytes)
        return out
    }

    /// The frames of a body, or nil when the last one is cut off.
    static func frames(_ data: Data) -> [(flags: UInt8, bytes: [UInt8])]? {
        let bytes = [UInt8](data)
        var out: [(UInt8, [UInt8])] = []
        var at = 0
        while at < bytes.count {
            let flags = bytes[at]
            guard let length = RcdpBytes.be(bytes, at + 1, 4), at + 5 + length <= bytes.count else { return nil }
            out.append((flags, Array(bytes[(at + 5)..<(at + 5 + length)])))
            at += 5 + length
        }
        return out
    }

    static func trailers(_ text: String) -> [String: String] {
        var out: [String: String] = [:]
        // Split on scalars, not Characters: `CR LF` is a single grapheme cluster, so a Character-wise
        // split never sees a newline in the CRLF line endings HTTP trailers use.
        let scalars = Array(text.unicodeScalars)
        var at = 0
        while at < scalars.count {
            var end = at
            while end < scalars.count, scalars[end] != "\n", scalars[end] != "\r" { end += 1 }
            let line = String(String.UnicodeScalarView(scalars[at..<end]))
            at = end + 1
            guard let split = line.firstIndex(of: ":") else { continue }
            let key = line[..<split].trimmingCharacters(in: .whitespaces).lowercased()
            let value = line[line.index(after: split)...].trimmingCharacters(in: .whitespaces)
            if !key.isEmpty { out[key] = value }
        }
        return out
    }

    /// The message of an OK answer, or the status the server reported.
    static func message(_ data: Data, httpStatus: Int, headers: [String: String]) -> Result<[UInt8], Failure> {
        let lowered = Dictionary(headers.map { ($0.key.lowercased(), $0.value) }, uniquingKeysWith: { _, last in last })
        var status = lowered["grpc-status"].flatMap(Int.init)
        var text = lowered["grpc-message"] ?? ""
        var message: [UInt8]?
        guard let frames = frames(data) else {
            if let code = status, code != 0 { return .failure(.status(code: code, message: text)) }
            return .failure(.malformed)
        }
        for frame in frames {
            if frame.flags & 0x80 != 0 {
                let parsed = trailers(String(decoding: frame.bytes, as: UTF8.self))
                if let code = parsed["grpc-status"].flatMap(Int.init) { status = code }
                if let messageText = parsed["grpc-message"] { text = messageText }
                continue
            }
            if frame.flags & 1 != 0 { return .failure(.compressed) }
            if message == nil { message = frame.bytes }
        }
        if let code = status, code != 0 { return .failure(.status(code: code, message: text)) }
        if let message { return .success(message) }
        if httpStatus < 200 || httpStatus > 299 { return .failure(.status(code: httpStatus, message: text)) }
        return .failure(.malformed)
    }
}

// MARK: - rcdp.v2 frames

/// One video sample and the JSON header that came with it.
struct RcdpVideoFrame: Sendable, Equatable {
    let sessionId: String
    let sequence: Int
    let codec: String
    let keyframe: Bool
    let codecEpoch: Int
    let widthPx: Int
    let heightPx: Int
    let captureTimestampUs: Int
    let payload: [UInt8]

    var isH264: Bool { codec == "h264" }
}

/// One `RAD2` audio packet: PCM s16le of one track, with its clock.
struct RcdpAudioPacket: Sendable, Equatable {
    static let magic = 0x5241_4432 // "RAD2"
    static let headerLength = 24

    let flags: UInt8
    let trackId: Int
    let sequence: Int
    let ptsUs: Int
    let frameSamples: Int
    let configEpoch: UInt8
    let pcm: [UInt8]
}

enum RcdpBinaryFrame: Sendable, Equatable {
    case video(RcdpVideoFrame)
    case audio(RcdpAudioPacket)
}

/// A server text frame: `{direction: "server", message: {type, payload}}`, or the bare
/// `{type, payload}` some builds write.
struct RcdpEvent: Sendable, Equatable {
    let type: String
    let payload: RcdpJSON.Object
}

enum RcdpEnvelope {
    static func parse(text: String) -> RcdpEvent? {
        guard let json = RcdpJSON.parse(text) else { return nil }
        var body = json
        if let direction = json["direction"]?.stringValue {
            guard direction == "server", let message = json["message"] else { return nil }
            body = message
        }
        guard let type = body["type"]?.stringValue else { return nil }
        return RcdpEvent(type: type, payload: body["payload"]?.objectValue ?? [:])
    }

    /// `{"type": …, "payload": …}`: the only shape the sandbox reads from a client.
    static func text(type: String, payload: RcdpJSON.Object = [:]) -> String {
        RcdpJSON.write(["type": .string(type), "payload": .object(payload)])
    }
}

enum RcdpFrames {
    /// `R`, version 2, a real track, a reserved byte at 23, and at least one sample after the header.
    static func parseAudio(_ bytes: [UInt8]) -> RcdpAudioPacket? {
        guard bytes.count > RcdpAudioPacket.headerLength, bytes[0] == 0x52, bytes[4] == 2, bytes[23] == 0 else { return nil }
        guard RcdpBytes.be(bytes, 0, 4) == RcdpAudioPacket.magic,
              let trackId = RcdpBytes.be(bytes, 6, 2), trackId > 0,
              let sequence = RcdpBytes.be(bytes, 8, 4),
              let pts = RcdpBytes.be(bytes, 12, 8),
              let samples = RcdpBytes.be(bytes, 20, 2) else { return nil }
        return RcdpAudioPacket(flags: bytes[5], trackId: trackId, sequence: sequence, ptsUs: pts,
                               frameSamples: samples, configEpoch: bytes[22],
                               pcm: Array(bytes[RcdpAudioPacket.headerLength...]))
    }

    /// `[u32 header length][u32 payload length][JSON header][payload]`; nil for anything that does
    /// not add up to the byte count, so a short read is never half-decoded.
    static func parseVideo(_ bytes: [UInt8]) -> RcdpVideoFrame? {
        guard bytes.count >= 8,
              let headerLength = RcdpBytes.be(bytes, 0, 4), headerLength >= 0, headerLength <= 1 << 20,
              let payloadLength = RcdpBytes.be(bytes, 4, 4), payloadLength >= 0,
              8 + headerLength + payloadLength == bytes.count else { return nil }
        let header = String(decoding: bytes[8..<(8 + headerLength)], as: UTF8.self)
        guard let json = RcdpJSON.parse(header) else { return nil }
        // `{"direction":"video","message":{…}}`, or the fields straight at the top.
        var message = json
        if json["direction"]?.stringValue == "video", let inner = json["message"] { message = inner }
        guard let codec = message["codec"]?.stringValue else { return nil }
        let keyframe = message["keyframe"].map { $0.boolValue ?? (($0.intValue ?? 0) != 0) } ?? false
        return RcdpVideoFrame(
            sessionId: message["session_id"]?.stringValue ?? "",
            sequence: message["sequence"]?.intValue ?? 0,
            codec: codec.lowercased(),
            keyframe: keyframe,
            codecEpoch: message["codec_epoch"]?.intValue ?? 0,
            widthPx: message["width_px"]?.intValue ?? 0,
            heightPx: message["height_px"]?.intValue ?? 0,
            captureTimestampUs: message["capture_timestamp_us"]?.intValue ?? 0,
            payload: Array(bytes[(8 + headerLength)..<(8 + headerLength + payloadLength)])
        )
    }

    static func parse(_ data: Data) -> RcdpBinaryFrame? {
        let bytes = [UInt8](data)
        if let audio = parseAudio(bytes) { return .audio(audio) }
        if let video = parseVideo(bytes) { return .video(video) }
        return nil
    }
}

// MARK: - H.264 bitstream

enum RcdpH264 {
    static let nalSps = 7
    static let nalPps = 8

    /// The NAL units of an Annex-B stream. Both `00 00 01` and `00 00 00 01` start a unit, and the
    /// padding zero of the long form belongs to the code, not to the unit before it.
    static func nalus(_ bytes: [UInt8]) -> [[UInt8]] {
        var starts: [(at: Int, codeLength: Int)] = []
        var at = 2
        while at < bytes.count {
            if bytes[at] == 1, bytes[at - 1] == 0, bytes[at - 2] == 0 {
                let codeLength = at >= 3 && bytes[at - 3] == 0 ? 4 : 3
                starts.append((at: at + 1 - codeLength, codeLength: codeLength))
                at += 1
                continue
            }
            at += 1
        }
        var out: [[UInt8]] = []
        for (index, start) in starts.enumerated() {
            let from = start.at + start.codeLength
            let to = index + 1 < starts.count ? starts[index + 1].at : bytes.count
            guard from < to else { continue }
            out.append(Array(bytes[from..<to]))
        }
        return out
    }

    static func nalType(_ nalu: [UInt8]) -> Int? {
        nalu.first.map { Int($0 & 0x1f) }
    }

    /// The first SPS and PPS in band (a keyframe carries both, and the decoder needs them before it
    /// can build a format description).
    static func parameterSets(_ bytes: [UInt8]) -> (sps: [UInt8]?, pps: [UInt8]?) {
        var sps: [UInt8]?
        var pps: [UInt8]?
        for nalu in nalus(bytes) {
            switch nalType(nalu) {
            case nalSps where sps == nil: sps = nalu
            case nalPps where pps == nil: pps = nalu
            default: break
            }
        }
        return (sps, pps)
    }

    /// Annex-B in, AVCC out: every unit preceded by its 4-byte big-endian length.
    static func avcc(_ nalus: [[UInt8]]) -> [UInt8] {
        var out: [UInt8] = []
        for nalu in nalus {
            out.append(contentsOf: RcdpBytes.be32(nalu.count))
            out.append(contentsOf: nalu)
        }
        return out
    }

    static func avcc(annexB bytes: [UInt8]) -> [UInt8] { avcc(nalus(bytes)) }
}

// MARK: - Input sequence

/// The sandbox drops an input batch whose numbers are not strictly increasing and answers
/// `error` with `code == "input_sequence_gap"` and the sequence it expected. One counter, one way
/// back in step.
struct RcdpInputSequencer: Sendable, Equatable {
    private(set) var nextSequence: Int = 1

    /// The `first_sequence` of a batch of `count` events; the counter moves past the batch.
    mutating func reserve(_ count: Int) -> Int {
        let first = nextSequence
        if count > 0 { nextSequence = first + count }
        return first
    }

    /// Start numbering at what the server asked for. An expected 0 means nothing is in flight.
    mutating func resync(expected: Int) {
        nextSequence = expected > 0 ? expected : 1
    }
}

// MARK: - Geometry

enum RcdpGeometry {
    /// What the screen is before her stream says otherwise: her desktop at 1280x800, her phone at 540x1200.
    static func defaultSize(phone: Bool) -> CGSize {
        phone ? CGSize(width: 540, height: 1200) : CGSize(width: 1280, height: 800)
    }

    /// The content rect of an aspect-fit inside `bounds` (the black bars are outside it).
    static func fitted(content: CGSize, in bounds: CGRect) -> CGRect {
        guard content.width > 0, content.height > 0, bounds.width > 0, bounds.height > 0 else { return bounds }
        let scale = min(bounds.width / content.width, bounds.height / content.height)
        let width = content.width * scale
        let height = content.height * scale
        return CGRect(x: bounds.minX + (bounds.width - width) / 2,
                      y: bounds.minY + (bounds.height - height) / 2,
                      width: width, height: height)
    }

    /// `rect` grown about its own center by `scale` and shifted by `offset`: the local zoom and pan.
    static func zoomed(rect: CGRect, scale: CGFloat, offset: CGSize) -> CGRect {
        guard scale > 0 else { return rect }
        let width = rect.width * scale
        let height = rect.height * scale
        return CGRect(x: rect.midX - width / 2 + offset.width, y: rect.midY - height / 2 + offset.height,
                      width: width, height: height)
    }

    /// Where a point of the view lands on her screen: nil when it misses the picture, clamped to
    /// 0…1 on its edge (a pan or a rounded corner lets a touch land a hair outside).
    static func normalized(point: CGPoint, rect: CGRect) -> CGPoint? {
        guard rect.width > 0, rect.height > 0 else { return nil }
        let tolerance: CGFloat = 0.5
        guard point.x >= rect.minX - tolerance, point.x <= rect.maxX + tolerance,
              point.y >= rect.minY - tolerance, point.y <= rect.maxY + tolerance else { return nil }
        let x = (point.x - rect.minX) / rect.width
        let y = (point.y - rect.minY) / rect.height
        return CGPoint(x: min(max(x, 0), 1), y: min(max(y, 0), 1))
    }

    /// The whole chain: aspect fit, local zoom and pan, normalized point.
    static func normalized(point: CGPoint, content: CGSize, in bounds: CGRect, scale: CGFloat, offset: CGSize) -> CGPoint? {
        normalized(point: point, rect: zoomed(rect: fitted(content: content, in: bounds), scale: scale, offset: offset))
    }
}

// MARK: - View ticket

extension ComputerViewTicket {
    /// The minted viewer URL hides its secret in the fragment (`…/viewer/#ticket=…&clipboard=on`):
    /// a fragment never reaches the server, and it must never reach a log either.
    static func extractTicket(from viewUrl: String) -> String? {
        guard let hash = viewUrl.firstIndex(of: "#") else { return nil }
        let fragment = viewUrl[viewUrl.index(after: hash)...]
        for pair in fragment.split(separator: "&") {
            guard let split = pair.firstIndex(of: "="), pair[pair.startIndex..<split] == "ticket" else { continue }
            let value = pair[pair.index(after: split)...]
            return value.isEmpty ? nil : String(value)
        }
        return nil
    }

    /// The base path of every call of this view.
    static func basePath(viewId: String) -> String { "/v1/computer/view/\(viewId)" }
}
