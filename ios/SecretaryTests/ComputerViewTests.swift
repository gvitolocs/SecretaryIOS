import XCTest
import UIKit
@testable import Secretary

/// Which way the screen turns, and how big the viewer is, depends on whose computer it is: Lucina's desktop is
/// a wide 1280x800 screen, her phone is a portrait 540x1200 Waydroid screen. Full-screening the phone must not
/// lay the iPhone sideways.
///
/// The rest of the file is the wire: `rcdp.v2` and the gRPC-web in front of it, checked on the bytes the sandbox
/// actually writes. Those are the parts of the native remote client that can be tested without a screen, a
/// decoder or her computer being awake.
@MainActor
final class ComputerViewTests: XCTestCase {
    func testTheAspectRatiosFollowTheSandbox() {
        let phone = LucinaComputerView.aspectRatio(for: "android")
        XCTAssertEqual(phone, 540.0 / 1200.0)
        XCTAssertLessThan(phone, 1.0, "her phone is taller than it is wide")

        let desktop = LucinaComputerView.aspectRatio(for: "workspace")
        XCTAssertEqual(desktop, 1280.0 / 800.0)
        XCTAssertGreaterThan(desktop, 1.0, "her desktop is wider than it is tall")
    }

    func testOnlyTheDesktopAsksForLandscape() {
        XCTAssertFalse(LucinaComputerView.requestsLandscapeOnFullScreen(for: "android"))
        XCTAssertTrue(LucinaComputerView.requestsLandscapeOnFullScreen(for: "workspace"))
    }

    func testThePhoneStaysPortraitFullScreen() {
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "android", fullScreen: true), .portrait)
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "android", fullScreen: false), .portrait)
    }

    func testTheDesktopTurnsLandscapeOnlyFullScreen() {
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "workspace", fullScreen: true), .allButUpsideDown)
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "workspace", fullScreen: false), .portrait)
    }

    func testTheInlinePhoneIsCappedAndTheDesktopIsNot() {
        XCTAssertEqual(LucinaComputerView.inlineMaxHeight(for: "android", containerHeight: 800), 544)
        XCTAssertEqual(LucinaComputerView.inlineMaxHeight(for: "android", containerHeight: 900), 560,
                       "a tall screen still gives a phone-sized window")
        XCTAssertNil(LucinaComputerView.inlineMaxHeight(for: "workspace", containerHeight: 800))
    }

    /// Only the landscape desktop full screen hides the status bar: her phone stays portrait, and keeping
    /// the status bar keeps the safe area (and so the notch clearance) rock-solid on every iOS version.
    func testTheStatusBarIsHiddenOnlyForTheDesktopFullScreen() {
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "android", fullScreen: false))
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "android", fullScreen: true),
                       "her phone's full screen is portrait, with its own top bar")
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "workspace", fullScreen: false))
        XCTAssertTrue(LucinaComputerView.hidesStatusBarInFullScreen(for: "workspace", fullScreen: true))
    }

    func testTheViewerToolbarIsHiddenOnlyFullScreen() {
        XCTAssertFalse(LucinaComputerView.hidesViewerToolbar(fullScreen: false))
        XCTAssertTrue(LucinaComputerView.hidesViewerToolbar(fullScreen: true),
                      "the app's own bar is the only chrome in full screen")
    }

    func testTheNavKeysAreNamedForTheBar() {
        XCTAssertEqual(LucinaComputerView.navLabel(.back), "Back")
        XCTAssertEqual(LucinaComputerView.navLabel(.home), "Home")
        XCTAssertEqual(LucinaComputerView.navLabel(.recents), "Recents")
    }

    // MARK: - The JSON of the socket

    func testTheEnvelopeJSONIsReadAndWrittenExactly() {
        checkEqual(RcdpJSON.parse("""
        {"a":1,"b":true,"c":false,"d":"x","e":null,"f":[1,2.5],"g":{"h":-3}}
        """),
                   .object(["a": .int(1), "b": .bool(true), "c": .bool(false), "d": .string("x"), "e": .null,
                            "f": .array([.int(1), .double(2.5)]), "g": .object(["h": .int(-3)])]),
                   "mixed object read")
        check(RcdpJSON.parse(#"{ "a" : 1, }"#) == nil, "a trailing comma is refused")
        check(RcdpJSON.parse(#"{a:1}"#) == nil, "an unquoted key is refused")
        check(RcdpJSON.parse(#"{"a":1} trailing"#) == nil, "junk after the document is refused")
        checkEqual(RcdpJSON.parse(#""a\/b\\c\nd\te""#), .string("a/b\\c\nd\te"), "escapes")
        checkEqual(RcdpJSON.parse("\"\""), .string(""), "an empty string")
        checkEqual(RcdpJSON.parse(#"{"text":"ærlig ø"}"#)?.stringValue, nil, "an object has no string value")
        checkEqual(RcdpJSON.parse("\"\\u00e9\""), .string("é"), "a \\u escape")
        checkEqual(RcdpJSON.parse("\"\\uD83D\\uDE00\""), .string("😀"), "a surrogate pair")
        check(RcdpJSON.parse("\"\\uD83D\"") == nil, "a lone surrogate is refused")
        checkEqual(RcdpJSON.parse(RcdpJSON.write(.object(["text": .string("😀 hi"), "bell": .string("a\u{07}b")]))),
                   .object(["text": .string("😀 hi"), "bell": .string("a\u{07}b")]),
                   "what she typed and a control byte come back the same way")
        checkEqual(RcdpJSON.parse("[[[[[[[[[[[1]]]]]]]]]]]")?.arrayValue?.count, 1, "nested arrays")
        check(RcdpJSON.parse(String(repeating: "[", count: 200) + String(repeating: "]", count: 200)) == nil,
              "recursion is bounded, so a hostile frame cannot overflow the stack")
        checkEqual(RcdpJSON.parse("1e3")?.intValue, 1000, "an exponent that is a whole number")
        checkEqual(RcdpJSON.parse("-0.5")?.doubleValue, -0.5, "a negative double")
        checkEqual(RcdpJSON.parse(#"{"sequence":7}"#)?.intValue, nil, "an object has no int value")

        checkEqual(RcdpJSON.write(["type": .string("frame_ack"),
                                   "payload": .object(["sequence": .int(7), "decode_queue": .int(0)])]),
                   #"{"payload":{"decode_queue":0,"sequence":7},"type":"frame_ack"}"#,
                   "keys are sorted, so one frame is always the same bytes")
        checkEqual(RcdpJSON.write(.bool(true)), "true", "a boolean is written as a boolean, not 1")
        checkEqual(RcdpJSON.write(.object(["precise": .bool(false), "button": .null])),
                   #"{"button":null,"precise":false}"#, "null and false survive")
        checkEqual(RcdpJSON.write(.string("say \"hi\"\n")), #""say \"hi\"\n""#, "what the owner types is escaped")
        checkEqual(RcdpJSON.parse(RcdpJSON.write(.object(["text": .string("ærlig ø"), "n": .int(128)]))),
                   .object(["text": .string("ærlig ø"), "n": .int(128)]), "round trip")
    }

    // MARK: - Protobuf

    func testProtobufFieldNumbersMatchTheSandbox() {
        checkEqual(varintBytes(0), [0x00], "varint 0")
        checkEqual(varintBytes(1), [0x01], "varint 1")
        checkEqual(varintBytes(127), [0x7f], "the last one-byte varint")
        checkEqual(varintBytes(128), [0x80, 0x01], "the first two-byte varint")
        checkEqual(varintBytes(300), [0xac, 0x02], "varint 300")
        checkEqual(varintBytes(600), [0xd8, 0x04], "the ticket ttl")
        checkEqual(varintBytes(1_920), [0x80, 0x0f], "the default max dimension")

        var string: [UInt8] = []
        Proto.putString(&string, 1, "abc")
        checkEqual(string, [0x0a, 0x03, 0x61, 0x62, 0x63], "tag and length")
        checkEqual(Proto.string(string, 1), "abc", "and it reads back")
        checkEqual(Proto.varint(string, 1), nil, "a length-delimited field is not a varint")

        check(Proto.entries(hex("08 96 01")) != nil, "a well-formed varint message")
        check(Proto.entries(hex("08 80")) == nil, "a truncated varint is refused")
        check(Proto.entries(hex("0a 05 abc")) == nil, "a short length-delimited field is refused")
        check(Proto.entries(hex("07 01")) == nil, "an unknown wire type is refused")
        check(Proto.entries(hex("00 01")) == nil, "field number 0 is refused")

        // A fixed 32 and a fixed 64 must be skipped, not mistaken for the payload we want.
        var mixed: [UInt8] = []
        Proto.putVarintField(&mixed, 3, 7)
        mixed.append(contentsOf: hex("0d 00 00 00 00 09 00 00 00 00 00 00 00 00"))
        Proto.putString(&mixed, 9, "late")
        checkEqual(Proto.varint(mixed, 3), 7, "the varint before them")
        checkEqual(Proto.string(mixed, 9), "late", "the string after them")

        var unpacked: [UInt8] = []
        Proto.putVarintField(&unpacked, 2, 1)
        Proto.putVarintField(&unpacked, 2, 3)
        checkEqual(Proto.varints(unpacked, 2), [1, 3], "an unpacked repeated field reads like a packed one")
    }

    // MARK: - StreamService

    func testOpenMediaAsksForTheStreamThisScreenCanDraw() {
        let open = RcdpStream.openMediaRequest(driving: false)
        checkEqual(open.codecs, [.h264, .png], "h264 first, PNG for the moments it cannot")
        checkEqual(open.policy, .viewOnly, "watch is view-only")
        checkEqual(open.maxFps, 60, "60 fps")
        checkEqual(open.maxDimension, 1920, "no more than 1920 across")
        checkEqual(open.ticketTtlSecs, 600, "a media ticket for ten minutes")
        checkEqual(open.audioCodec, 2, "s16le PCM")
        checkEqual(open.audioFrameMs, 20, "20 ms frames")

        let bytes = open.bytes
        checkEqual(Proto.lens(bytes, 1).count, 1, "one target")
        checkEqual(Proto.string(Proto.lens(bytes, 1)[0], 1), "", "an empty display id is still written")
        checkEqual(Proto.varints(bytes, 2), [1, 3], "the codec list, packed")
        checkEqual(Proto.varint(bytes, 3), 60, "max_fps")
        checkEqual(Proto.varint(bytes, 4), 1920, "max_dimension")
        checkEqual(Proto.varint(bytes, 6), 1, "session_policy")
        checkEqual(Proto.varint(Proto.lens(bytes, 8)[0], 1), 600, "ticket_ttl seconds")
        let audio = Proto.lens(bytes, 10)
        checkEqual(audio.count, 1, "audio options")
        checkEqual(Proto.varint(audio[0], 1), 1, "audio enabled")
        let encoding = Proto.lens(audio[0], 3)
        checkEqual(Proto.varint(encoding[0], 1), 2, "codec")
        checkEqual(Proto.varint(encoding[0], 7), 20, "frame_ms")

        // Driving asks for the activation policy and names the screen.
        var driven = RcdpStream.openMediaRequest(driving: true, displayId: "eDP-1")
        driven.codecs = [.h264]
        let drivenBytes = driven.bytes
        checkEqual(Proto.string(Proto.lens(drivenBytes, 1)[0], 1), "eDP-1", "display_id")
        checkEqual(Proto.varint(drivenBytes, 6), 3, "allow_activation")
        checkEqual(Proto.varints(drivenBytes, 2), [1], "one codec")
    }

    func testTheMediaAnswerCarriesTheSocketAndTheDecoder() {
        var reply: [UInt8] = []
        Proto.putString(&reply, 1, "media-77")
        Proto.putString(&reply, 2, "sub-99")
        Proto.putString(&reply, 4, "/media?ticket=sub-99")
        Proto.putVarintField(&reply, 6, 1)
        var pixel: [UInt8] = []
        Proto.putVarintField(&pixel, 1, 1280)
        Proto.putVarintField(&pixel, 2, 800)
        var shape: [UInt8] = []
        Proto.putLen(&shape, 1, pixel)
        Proto.putLen(&reply, 12, shape)
        var enc: [UInt8] = []
        Proto.putVarintField(&enc, 1, 2)
        Proto.putVarintField(&enc, 2, 48_000)
        Proto.putVarintField(&enc, 3, 2)
        Proto.putVarintField(&enc, 7, 20)
        var negotiated: [UInt8] = []
        Proto.putLen(&negotiated, 2, enc)
        Proto.putLen(&reply, 14, negotiated)

        guard let parsed = RcdpOpenMediaResponse(bytes: reply) else { return XCTFail("the answer decodes") }
        checkEqual(parsed.mediaSessionId, "media-77", "the media session every frame and ack names")
        checkEqual(parsed.ticket, "sub-99", "the socket's own ticket")
        checkEqual(parsed.wsPath, "/media?ticket=sub-99", "the socket path")
        checkEqual(parsed.codec, .h264, "the codec it picked")
        checkEqual(parsed.geometry.widthPx, 1280, "width_px")
        checkEqual(parsed.geometry.heightPx, 800, "height_px")
        checkEqual(parsed.audio.codec, 2, "the audio codec")
        checkEqual(parsed.audio.sampleRateHz, 48_000, "sample_rate_hz")
        checkEqual(parsed.audio.channels, 2, "channels")
        checkEqual(parsed.audio.frameMs, 20, "frame_ms")
        check(RcdpOpenMediaResponse(bytes: hex("ff ff ff")) == nil, "a malformed answer is refused, not guessed at")

        // One ticket in the URL, whichever way the server wrote it.
        checkEqual(parsed.socketPath(fallbackTicket: "ignored"), "/media?ticket=sub-99", "an existing ticket is kept")
        var bare: [UInt8] = []
        Proto.putString(&bare, 4, "/media")
        checkEqual(RcdpOpenMediaResponse(bytes: bare)?.socketPath(fallbackTicket: "TK"), "/media?ticket=TK", "the ticket is appended")
        var query: [UInt8] = []
        Proto.putString(&query, 4, "/media?space=1")
        checkEqual(RcdpOpenMediaResponse(bytes: query)?.socketPath(fallbackTicket: "TK"), "/media?space=1&ticket=TK",
                   "a ticket joins the query it found")
        checkEqual(RcdpOpenMediaResponse(bytes: bare)?.socketPath(fallbackTicket: ""), "/media", "and nothing is appended to nothing")
    }

    /// The path the client actually opens is the view's own `/media` whenever the answer names something else
    /// (a proxy will not serve some of the paths Cua writes) — and the ticket of the answer it replaced rides
    /// along, or the socket opens unauthenticated.
    func testTheFallbackMediaPathKeepsTheQuery() {
        checkEqual(RcdpSession.mediaPath("/media?ticket=sub-99"), "/media?ticket=sub-99", "the path that works is left alone")
        checkEqual(RcdpSession.mediaPath("/media"), "/media", "and so is one with no ticket")
        checkEqual(RcdpSession.mediaPath("/v1/computer/view/abc/media?ticket=sub-99"), "/media?ticket=sub-99",
                   "a path the proxy will not serve keeps the ticket it came with")
        checkEqual(RcdpSession.mediaPath("/spaces/7/stream"), "/media", "a path with no query gets no query")
        checkEqual(RcdpSession.mediaPath(""), "/media", "and an empty answer falls back too")
    }

    func testTheTargetListGivesOpenMediaItsDisplay() {
        var target: [UInt8] = []
        var display: [UInt8] = []
        Proto.putString(&display, 1, "eDP-1")
        Proto.putLen(&target, 1, display)
        var blank: [UInt8] = []
        var emptyDisplay: [UInt8] = []
        Proto.putString(&emptyDisplay, 1, "")
        Proto.putLen(&blank, 1, emptyDisplay)
        var list: [UInt8] = []
        Proto.putLen(&list, 1, target)
        Proto.putLen(&list, 1, blank)
        checkEqual(RcdpStream.listTargetsDisplayIds(list), ["eDP-1", ""], "one id per target, an empty one kept")
        checkEqual(RcdpStream.listTargetsDisplayIds(hex("ff ff")), [], "a malformed list answers nothing")
        checkEqual(RcdpStream.listTargetsRequest, [], "ListTargets takes no message")

        var close: [UInt8] = []
        Proto.putString(&close, 1, "media-77")
        checkEqual(RcdpStream.closeMediaRequest(sessionId: "media-77"), close, "CloseMedia names the session")
    }

    // MARK: - ClipboardService

    func testTheClipboardCrossesBothWaysAndKeepsFilesBehind() {
        var content: [UInt8] = []
        Proto.putString(&content, 1, "her text")
        Proto.putLen(&content, 2, Array("only/a/path".utf8))
        Proto.putLen(&content, 3, hex("89 50 4e 47"))
        var reply: [UInt8] = []
        Proto.putLen(&reply, 1, content)
        Proto.putVarintField(&reply, 2, 42)

        guard let clip = RcdpGetClipboardResponse(bytes: reply) else { return XCTFail("the clipboard decodes") }
        checkEqual(clip.content.text, "her text", "text")
        checkEqual(clip.content.imagePng, hex("89 50 4e 47"), "a png travels with it")
        checkEqual(clip.generation, 42, "the generation to ack")

        var request = RcdpStream.setClipboardRequest(clip.content)
        checkEqual(Proto.string(Proto.lens(request, 1)[0], 1), "her text", "SetClipboardRequest nests the content")
        checkEqual(Proto.len(Proto.lens(request, 1)[0], 2), nil, "a file path never leaves the phone")
        checkEqual(RcdpStream.setClipboardResponseGeneration(hex("08 2a")), 42, "the answer's generation")

        var mine = RcdpClipboardContent()
        mine.text = "phone text"
        request = RcdpStream.setClipboardRequest(mine)
        checkEqual(Proto.string(Proto.lens(request, 1)[0], 1), "phone text", "outgoing text")
        checkEqual(Proto.len(Proto.lens(request, 1)[0], 3), nil, "and no png when there is none")

        check(RcdpClipboardContent(bytes: hex("ff ff ff")) == nil, "malformed content is refused")
        check(RcdpClipboardContent().isEmpty, "nothing in, nothing out")
    }

    // MARK: - gRPC-web

    func testGrpcWebFramesWhatTheProxyAnswers() {
        var openBytes: [UInt8] = []
        Proto.putString(&openBytes, 1, "x")
        let framed = GrpcWeb.requestBytes(openBytes)
        checkEqual(framed.first, 0, "the request is uncompressed")
        checkEqual(RcdpBytes.be([UInt8](framed), 1, 4), openBytes.count, "the length follows the flag byte")
        checkEqual([UInt8](framed).count, 5 + openBytes.count, "five bytes of frame header")
        checkEqual(GrpcWeb.frames(framed)?.count, 1, "one request frame")

        var reply: [UInt8] = []
        Proto.putString(&reply, 1, "media-77")
        var body = Data(GrpcWeb.frame(flags: 0, reply))
        body.append(Data(GrpcWeb.frame(flags: 0x80, Array("grpc-status: 0\r\ngrpc-message: ok\r\n".utf8))))
        checkEqual(message(GrpcWeb.message(body, httpStatus: 200, headers: [:])), reply,
                   "the message survives the framing and the trailers")
        checkEqual(GrpcWeb.frames(Data([0]))?.count, nil, "half a frame is refused, not waited on")

        var badBody = Data(GrpcWeb.frame(flags: 0, reply))
        badBody.append(Data(GrpcWeb.frame(flags: 0x80, Array("grpc-status: 12\r\ngrpc-message: unimplemented\r\n".utf8))))
        checkEqual(failure(GrpcWeb.message(badBody, httpStatus: 200, headers: [:])),
                   .status(code: 12, message: "unimplemented"), "a status in the trailers is the real verdict")
        checkEqual(failure(GrpcWeb.message(Data(), httpStatus: 200, headers: ["Grpc-Status": "5", "Grpc-Message": "not found"])),
                   .status(code: 5, message: "not found"), "the trailers-only answer, with the keys as the server wrote them")
        checkEqual(failure(GrpcWeb.message(Data(reply), httpStatus: 200, headers: ["content-type": "application/grpc-web+proto"])),
                   .malformed, "an unframed body is refused")
        checkEqual(failure(GrpcWeb.message(Data(GrpcWeb.frame(flags: 1, reply)), httpStatus: 200, headers: [:])),
                   .compressed, "a compressed frame is refused rather than passed on as her screen")
        checkEqual(failure(GrpcWeb.message(Data(), httpStatus: 404, headers: [:])), .status(code: 404, message: ""),
                   "an http error with no grpc status still says what failed")
        checkEqual(GrpcWeb.trailers("grpc-status: 0\r\nGrpc-Message: Hello\r\n"),
                   ["grpc-status": "0", "grpc-message": "Hello"], "CRLF lines, keys lowercased")
        checkEqual(message(GrpcWeb.message(Data(GrpcWeb.frame(flags: 0, reply) + GrpcWeb.frame(flags: 0, [1, 2])),
                                           httpStatus: 200, headers: [:])), reply, "the first message frame is the answer")
    }

    // MARK: - rcdp.v2 binary frames

    func testVideoFramesComeOffTheWireIntact() {
        let header = RcdpJSON.write(["direction": .string("video"), "message": .object([
            "session_id": .string("media-77"), "sequence": .int(9), "codec": .string("h264"),
            "keyframe": .bool(true), "codec_epoch": .int(2), "width_px": .int(1280), "height_px": .int(800),
            "capture_timestamp_us": .int(1_234_567),
        ])])
        let payload: [UInt8] = hex("00 00 00 01 65 aa bb")
        guard case .video(let frame)? = RcdpFrames.parse(Data(wire(header: header, payload: payload))) else {
            return XCTFail("the video frame parses")
        }
        checkEqual(frame.sessionId, "media-77", "which media session it belongs to")
        checkEqual(frame.sequence, 9, "sequence")
        checkEqual(frame.codec, "h264", "codec")
        check(frame.isH264, "and the flag the viewer reads")
        check(frame.keyframe, "keyframe")
        checkEqual(frame.codecEpoch, 2, "codec_epoch: a new one means the decoder starts over")
        checkEqual(frame.widthPx, 1280, "width_px")
        checkEqual(frame.heightPx, 800, "height_px")
        checkEqual(frame.captureTimestampUs, 1_234_567, "capture_timestamp_us")
        checkEqual(frame.payload, payload, "the NALUs, start codes and all")

        // A frame that does not add up is dropped whole: half a NALU would corrupt everything after it.
        let good = wire(header: header, payload: payload)
        checkEqual(RcdpFrames.parse(Data(good.dropLast())), nil, "one byte short")
        checkEqual(RcdpFrames.parse(Data(good + [0])), nil, "one byte too many")
        var liar = good
        liar[0...3] = Array(RcdpBytes.be32(4096))[0...3]
        checkEqual(RcdpFrames.parse(Data(liar)), nil, "a header length that lies")
        var huge = good
        huge[0...3] = Array(RcdpBytes.be32(1 << 24))[0...3]
        checkEqual(RcdpFrames.parse(Data(huge)), nil, "a header over the cap")
        checkEqual(RcdpFrames.parse(Data([0, 0, 0, 4] + [0, 0, 0, 0] + Array("nope".utf8))), nil, "a header that is not JSON")

        // The shape without the proxy's wrapper, and a 1 written where true should be.
        let flat = #"{"type":"video","session_id":"s","sequence":1,"codec":"PNG","keyframe":1}"#
        let flatWire = wire(header: flat, payload: [0xff, 0xd8])
        guard case .video(let png)? = RcdpFrames.parse(Data(flatWire)) else { return XCTFail("the flat header parses") }
        checkEqual(png.codec, "png", "PNG is lowercased to the same name as h264")
        checkEqual(png.payload, [0xff, 0xd8], "payload")
        check(png.keyframe, "1 reads as a keyframe")
        checkEqual(RcdpFrames.parse(Data(flatWire + [0])), nil, "the length has to add up here too")

        let noCodec = #"{"direction":"video","message":{"session_id":"s"}}"#
        checkEqual(RcdpFrames.parse(Data(wire(header: noCodec, payload: []))), nil, "a header with no codec is not a frame")
    }

    func testAudioPacketsAreTheHeaderAndThePCM() {
        guard case .audio(let packet)? = RcdpFrames.parse(Data(audioFrame(track: 1, sequence: 4, pts: 987_654_321,
                                                                        samples: 960, pcm: [1, 2, 3, 4, 5, 6]))) else {
            return XCTFail("the audio frame parses")
        }
        checkEqual(packet.flags, 0, "flags")
        checkEqual(packet.trackId, 1, "track")
        checkEqual(packet.sequence, 4, "sequence")
        checkEqual(packet.ptsUs, 987_654_321, "pts")
        checkEqual(packet.frameSamples, 960, "samples per frame")
        checkEqual(packet.configEpoch, 3, "the audio config epoch")
        checkEqual(packet.pcm, [1, 2, 3, 4, 5, 6], "s16le, interleaved")

        checkEqual(RcdpFrames.parse(Data(audioFrame(track: 1, sequence: 4, pts: 1, samples: 960, pcm: []))), nil,
                   "an empty packet is refused")
        checkEqual(RcdpFrames.parse(Data(audioFrame(track: 0, sequence: 4, pts: 1, samples: 960, pcm: [1, 2]))), nil,
                   "track 0 is not a track")
        checkEqual(RcdpFrames.parse(Data(brokenAudio { $0[4] = 3 })), nil, "only version 2")
        checkEqual(RcdpFrames.parse(Data(brokenAudio { $0[23] = 1 })), nil, "the reserved byte has to be zero")
        checkEqual(RcdpFrames.parse(Data(brokenAudio { $0[0] = 0x53 })), nil, "the magic is RAD2")
        checkEqual(RcdpFrames.parse(Data([0x52, 0x41, 0x44])), nil, "too short to be anything")
    }

    // MARK: - Text envelopes

    func testEventsAreReadFromBothShapesAndWrittenOneWay() {
        let wrapped = #"{"direction":"server","message":{"type":"hello","payload":{"protocol":"rcdp.v2"}}}"#
        checkEqual(RcdpEnvelope.parse(text: wrapped)?.type, "hello", "the proxy's wrapper is unwrapped")
        checkEqual(RcdpEnvelope.parse(text: wrapped)?.payload["protocol"]?.stringValue, "rcdp.v2", "and the payload survives")
        checkEqual(RcdpEnvelope.parse(text: #"{"type":"session_opened","payload":{"session_id":"media-77"}}"#)?
                    .payload["session_id"]?.stringValue, "media-77", "the bare event the sandbox writes itself")
        check(RcdpEnvelope.parse(text: #"{"direction":"server","type":"lifecycle","payload":{"state":"resumed"}}"#) == nil,
              "a wrapped event carries its body in message, or it is nothing")
        check(RcdpEnvelope.parse(text: #"{"direction":"client","message":{"type":"hello","payload":{}}}"#) == nil,
              "our own frames are not events")
        checkEqual(RcdpEnvelope.parse(text: "not json"), nil, "junk")
        checkEqual(RcdpEnvelope.parse(text: #"{"payload":{}}"#), nil, "an event without a type")
        checkEqual(RcdpEnvelope.parse(text: #"{"type":"lifecycle","payload":{"geometry":{"width_px":540}}}"#)?
                    .payload["geometry"]?["height_px"], nil, "a missing nested key")
        checkEqual(RcdpEnvelope.parse(text: #"{"type":"lifecycle","payload":{"geometry":{"width_px":540}}}"#)?
                    .payload["geometry"]?["width_px"]?.intValue, 540, "a nested read")

        checkEqual(RcdpEnvelope.text(type: "frame_ack", payload: ["session_id": .string("s"), "sequence": .int(3),
                                                                  "decode_queue": .int(0)]),
                   #"{"payload":{"decode_queue":0,"sequence":3,"session_id":"s"},"type":"frame_ack"}"#, "the ack")
        checkEqual(RcdpEnvelope.text(type: "request_keyframe", payload: ["session_id": .string("s")]),
                   #"{"payload":{"session_id":"s"},"type":"request_keyframe"}"#, "a keyframe request")
        checkEqual(RcdpEnvelope.text(type: "interactive_input", payload: [
            "session_id": .string("s"), "first_sequence": .int(1),
            "events": .array([.object(["kind": .string("text_commit"), "text": .string("he\"llo")])]),
        ]), #"{"payload":{"events":[{"kind":"text_commit","text":"he\"llo"}],"first_sequence":1,"session_id":"s"},"type":"interactive_input"}"#,
           "input escapes what the owner types")
    }

    // MARK: - H.264

    func testAnnexBIsTurnedIntoWhatTheDecoderWants() {
        let annexB = hex("00 00 00 01 67 42 00 0a 00 00 01 68 ce 84 00 00 01 65 11 22 33")
        let nalus = RcdpH264.nalus(annexB)
        checkEqual(nalus.count, 3, "three units")
        checkEqual(nalus.first, hex("67 42 00 0a"), "the SPS, without its start code")
        checkEqual(nalus.dropFirst().first, hex("68 ce 84"), "the PPS")
        checkEqual(nalus.last, hex("65 11 22 33"), "the IDR")
        checkEqual(RcdpH264.nalus([]), [], "an empty stream")
        checkEqual(RcdpH264.nalus(hex("00 00 01")), [], "a start code alone is no unit")
        checkEqual(RcdpH264.nalus(hex("00 00 01 65 aa 00 00 01 bb")), [hex("65 aa"), hex("bb")],
                   "the padding zero of the long code belongs to the code")
        checkEqual(RcdpH264.nalus(hex("67 aa 00 00 01 bb")), [hex("bb")], "a stream that starts mid-unit")
        checkEqual(RcdpH264.nalType(hex("65 11")), 5, "IDR")
        checkEqual(RcdpH264.nalType(hex("67")), 7, "SPS")
        checkEqual(RcdpH264.nalType([]), nil, "nothing")

        let sets = RcdpH264.parameterSets(annexB)
        checkEqual(sets.sps, hex("67 42 00 0a"), "SPS found")
        checkEqual(sets.pps, hex("68 ce 84"), "PPS found")
        checkEqual(RcdpH264.parameterSets(hex("00 00 01 65 aa")).sps, nil, "a delta frame carries neither")

        checkEqual(RcdpH264.avcc(nalus), hex("00 00 00 04 67 42 00 0a 00 00 00 03 68 ce 84 00 00 00 04 65 11 22 33"),
                   "AVCC: every unit prefixed with its 4-byte length")
        checkEqual(RcdpH264.avcc(annexB: annexB), RcdpH264.avcc(nalus), "the convenience path is the same bytes")
    }

    // MARK: - The picture path

    /// A stream that opens mid-picture starts a wait for the next keyframe, and the keyframe that ends that
    /// wait has to be delivered with it: clearing the flag after the guard would leave the session waiting
    /// for a frame it just threw away, in an epoch it is already inside.
    func testAKeyframeEndsTheWaitInTheSameFrame() {
        let session = RcdpSession()
        var pictures: [String] = []
        session.onPicture = { picture in
            switch picture {
            case .reset: pictures.append("reset")
            case let .video(frame): pictures.append("video:\(frame.sequence)")
            case .still: pictures.append("still")
            }
        }

        session.handleBinary(videoFrame(sequence: 1, keyframe: false, epoch: 3))
        checkEqual(pictures, ["reset"], "a new epoch resets the decoder and waits for its keyframe")
        session.handleBinary(videoFrame(sequence: 2, keyframe: false, epoch: 3))
        checkEqual(pictures, ["reset"], "the next delta carries nothing to start from, and is not a new epoch")
        session.handleBinary(videoFrame(sequence: 3, keyframe: true, epoch: 3))
        checkEqual(pictures, ["reset", "video:3"], "the keyframe itself gets through, in the frame that ends the wait")
        session.handleBinary(videoFrame(sequence: 4, keyframe: false, epoch: 3))
        checkEqual(pictures, ["reset", "video:3", "video:4"], "and the deltas after it ride on it")

        session.handleBinary(videoFrame(sequence: 5, keyframe: false, epoch: 4))
        checkEqual(pictures, ["reset", "video:3", "video:4", "reset"], "another epoch is another wait")
        session.handleBinary(videoFrame(sequence: 6, keyframe: true, epoch: 4))
        checkEqual(pictures, ["reset", "video:3", "video:4", "reset", "video:6"],
                   "and it ends the same way: with the keyframe that rescues it")
    }

    // MARK: - Her phone under one finger, and the picture through a take over

    /// Her phone takes the finger itself. A double-tap recognizer there would hold every tap back until it had
    /// failed, and a long press would arrive as a right click, which Android reads as Back.
    func testHerPhoneTakesTheFingerAndHerDesktopKeepsItsPointer() {
        let view = RemoteScreenView(frame: CGRect(x: 0, y: 0, width: 270, height: 600))
        func on(_ type: UIGestureRecognizer.Type) -> Bool {
            (view.gestureRecognizers ?? []).contains { $0.isKind(of: type) && $0.isEnabled }
        }
        func dragFingers() -> Int? {
            (view.gestureRecognizers ?? []).compactMap { $0 as? UIPanGestureRecognizer }.first?.minimumNumberOfTouches
        }

        XCTAssertTrue(on(UITapGestureRecognizer.self), "her desktop is clicked")
        XCTAssertTrue(on(UILongPressGestureRecognizer.self), "and right-clicked")
        XCTAssertFalse(on(RemoteFingerGesture.self))
        checkEqual(dragFingers(), 1, "one finger drags her pointer")

        view.phone = true
        XCTAssertTrue(on(RemoteFingerGesture.self), "her phone gets the finger as it lands")
        XCTAssertFalse(on(UITapGestureRecognizer.self), "nothing holds a tap back")
        XCTAssertFalse(on(UILongPressGestureRecognizer.self), "a hold stays a hold")
        checkEqual(dragFingers(), 2, "one finger is never taken for a drag of the picture")
        XCTAssertTrue(on(UIPinchGestureRecognizer.self), "two fingers still zoom")

        view.phone = false
        XCTAssertTrue(on(UITapGestureRecognizer.self))
        XCTAssertFalse(on(RemoteFingerGesture.self))
    }

    /// The first live frame is what a take over may keep on the glass; leaving the screen forgets it.
    func testAPictureIsKeptOnlyOnceThereIsOne() {
        let session = RcdpSession()
        XCTAssertFalse(session.hasPicture)
        XCTAssertFalse(session.switching)
        session.handleBinary(videoFrame(sequence: 1, keyframe: true, epoch: 1))
        XCTAssertTrue(session.hasPicture)
        XCTAssertFalse(session.switching, "a live picture is not a switch")
        XCTAssertLessThan(RcdpSession.quietAfter * 2, RcdpSession.stallTimeout,
                          "a still screen is asked for a frame, twice, before it is called dead")
    }

    // MARK: - Input sequence, ticket, geometry

    func testInputBatchesAreNumberedUpToTheGap() {
        var sequencer = RcdpInputSequencer()
        checkEqual(sequencer.reserve(3), 1, "the first batch starts at 1")
        checkEqual(sequencer.reserve(1), 4, "the next follows it")
        checkEqual(sequencer.reserve(0), 5, "an empty batch advances nothing")
        checkEqual(sequencer.nextSequence, 5, "so the counter stays")
        sequencer.resync(expected: 40)
        checkEqual(sequencer.reserve(2), 40, "a gap is closed at the sequence the sandbox asked for")
        checkEqual(sequencer.nextSequence, 42, "and past it")
        sequencer.resync(expected: 0)
        checkEqual(sequencer.nextSequence, 1, "an expected 0 means nothing is in flight")
    }

    /// The ticket is a secret: it rides in the URL's fragment, which never reaches the server, and it must never
    /// reach a log either.
    func testTheTicketIsReadOutOfTheFragmentAndNowhereElse() {
        let viewUrl = "/v1/computer/view/6f717dbd01f4c8e1a2b3c4d5e6f70819234567ab89cdef0123456789abcd0099/viewer/"
            + "#ticket=s-3f9a&clipboard=on&audio=off&mode=control"
        checkEqual(ComputerViewTicket.extractTicket(from: viewUrl), "s-3f9a", "the fragment carries it")
        checkEqual(ComputerViewTicket.extractTicket(from: "/v1/computer/view/x/viewer/#mode=watch"), nil, "no ticket")
        checkEqual(ComputerViewTicket.extractTicket(from: "/v1/computer/view/x/viewer/#ticket="), nil, "an empty one")
        checkEqual(ComputerViewTicket.extractTicket(from: "/v1/computer/view/x/viewer/#clipboard=on&ticket=second"), "second",
                   "not the first pair")
        checkEqual(ComputerViewTicket.extractTicket(from: "/v1/computer/view/x/viewer"), nil, "no fragment at all")
        checkEqual(ComputerViewTicket.extractTicket(from: "#tickets=not"), nil, "a near miss is not the ticket")
        checkEqual(ComputerViewTicket.basePath(viewId: "abc123"), "/v1/computer/view/abc123", "the view's own paths")
    }

    func testATouchLandsWhereHerScreenIs() {
        let desktop = CGSize(width: 1280, height: 800)
        let portrait = CGRect(x: 0, y: 0, width: 400, height: 800)
        let fitted = RcdpGeometry.fitted(content: desktop, in: portrait)
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 200, y: 400), rect: fitted), CGPoint(x: 0.5, y: 0.5),
                   "the middle is the middle")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 0, y: 275), rect: fitted), CGPoint(x: 0, y: 0), "top left")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 400, y: 525), rect: fitted), CGPoint(x: 1, y: 1), "bottom right")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 200, y: 100), rect: fitted), nil,
                   "the letterbox bar is not her screen: a tap there must not click")
        let zoomed = RcdpGeometry.zoomed(rect: fitted, scale: 2, offset: CGSize(width: 10, height: -5))
        checkEqual(zoomed, CGRect(x: -190, y: 145, width: 800, height: 500), "zoom about the center, then pan")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 200, y: 400), rect: zoomed), CGPoint(x: 0.4875, y: 0.51),
                   "the same finger, read through the zoom")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: 20, y: 400), content: desktop, in: portrait, scale: 2,
                                           offset: .zero)?.x, 0.275, "the whole chain at 2x")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: -0.4, y: 275), rect: fitted), CGPoint(x: 0, y: 0),
                   "a touch a hair outside is clamped to the edge")
        checkEqual(RcdpGeometry.normalized(point: CGPoint(x: -2, y: 275), rect: fitted), nil, "and past the tolerance it is nothing")
        checkEqual(RcdpGeometry.normalized(point: .zero, rect: .zero), nil, "an empty rect maps nothing")

        checkEqual(RcdpGeometry.defaultSize(phone: false), CGSize(width: 1280, height: 800), "her desktop before the stream speaks")
        checkEqual(RcdpGeometry.defaultSize(phone: true), CGSize(width: 540, height: 1200), "and her phone")
        let phoneFitted = RcdpGeometry.fitted(content: CGSize(width: 540, height: 1200),
                                              in: CGRect(x: 0, y: 0, width: 390, height: 500))
        checkEqual(phoneFitted.width, 225, "her tall phone fits by height")
        checkEqual(phoneFitted.height, 500, "so the height fills the box")
        let phoneWide = RcdpGeometry.fitted(content: CGSize(width: 540, height: 1200),
                                            in: CGRect(x: 0, y: 0, width: 300, height: 600))
        checkEqual(phoneWide.width, 270, "the width is what the height leaves")
        checkEqual(phoneWide.height, 600, "and is centered, not pinned")
        checkEqual(phoneWide.minX, 15, "with equal bars on both sides")
    }
}

private func check(_ condition: Bool, _ label: String, file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertTrue(condition, label, file: file, line: line)
}

private func checkEqual<T: Equatable>(_ got: T?, _ want: T?, _ label: String,
                                      file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertEqual(got, want, label, file: file, line: line)
}

private func hex(_ text: String) -> [UInt8] {
    text.split(separator: " ").compactMap { UInt8(String($0), radix: 16) }
}

private func varintBytes(_ value: UInt64) -> [UInt8] {
    var out: [UInt8] = []
    Proto.putVarint(&out, value)
    return out
}

private func failure(_ result: Result<[UInt8], GrpcWeb.Failure>) -> GrpcWeb.Failure? {
    if case let .failure(failure) = result { return failure }
    return nil
}

private func message(_ result: Result<[UInt8], GrpcWeb.Failure>) -> [UInt8]? {
    if case let .success(bytes) = result { return bytes }
    return nil
}

/// `[u32 header length][u32 payload length][header][payload]`, the way the sandbox writes it.
private func wire(header: String, payload: [UInt8]) -> [UInt8] {
    var out: [UInt8] = []
    let headerBytes = Array(header.utf8)
    out.append(contentsOf: RcdpBytes.be32(headerBytes.count))
    out.append(contentsOf: RcdpBytes.be32(payload.count))
    out.append(contentsOf: headerBytes)
    out.append(contentsOf: payload)
    return out
}

/// One h264 video frame of one codec epoch, as the sandbox writes it. The payload is an IDR without its
/// parameter sets: the session routes on the header, and the decoder is another test's business.
private func videoFrame(sequence: Int, keyframe: Bool, epoch: Int, mediaSession: String = "") -> Data {
    let header = RcdpJSON.write(["direction": .string("video"), "message": .object([
        "session_id": .string(mediaSession), "sequence": .int(sequence), "codec": .string("h264"),
        "keyframe": .bool(keyframe), "codec_epoch": .int(epoch),
    ])])
    return Data(wire(header: header, payload: hex("00 00 00 01 65 aa bb")))
}

/// `RAD2`, 24 bytes of header, then the PCM.
private func audioFrame(track: Int, sequence: Int, pts: Int, samples: Int, pcm: [UInt8],
                        configEpoch: UInt8 = 3, flags: UInt8 = 0) -> [UInt8] {
    var out: [UInt8] = [0x52, 0x41, 0x44, 0x32, 2, flags]
    out.append(contentsOf: [UInt8((track >> 8) & 0xff), UInt8(track & 0xff)])
    out.append(contentsOf: RcdpBytes.be32(sequence))
    for shift in stride(from: 56, through: 0, by: -8) { out.append(UInt8((pts >> shift) & 0xff)) }
    out.append(contentsOf: [UInt8((samples >> 8) & 0xff), UInt8(samples & 0xff)])
    out.append(configEpoch)
    out.append(0)
    out.append(contentsOf: pcm)
    return out
}

/// A well-formed audio packet, with one byte changed to break it.
private func brokenAudio(_ mangle: (inout [UInt8]) -> Void) -> [UInt8] {
    var out = audioFrame(track: 1, sequence: 4, pts: 1, samples: 960, pcm: [1, 2])
    mangle(&out)
    return out
}
