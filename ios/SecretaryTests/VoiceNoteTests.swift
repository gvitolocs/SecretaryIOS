import XCTest
import CoreGraphics
@testable import Secretary

final class VoiceWaveformTests: XCTestCase {
    func testDownsamplesToSixtyFourBucketsKeepingEachSlicesPeak() {
        // 128 levels: every odd one loud, so each bucket of two has a 1.0 in it.
        let levels = (0..<128).map { $0 % 2 == 1 ? Float(1) : Float(0.1) }
        let bytes = VoiceWaveform.bytes(levels)
        XCTAssertEqual(bytes.count, 64)
        XCTAssertTrue(bytes.allSatisfy { $0 == 255 })
    }

    func testUnevenSlicesCoverEveryLevel() {
        var levels = [Float](repeating: 0, count: 100)
        levels[99] = 0.5
        let bytes = VoiceWaveform.bytes(levels)
        XCTAssertEqual(bytes.count, 64)
        XCTAssertEqual(bytes.last, 128, "the last level lands in the last bucket (0.5 × 255 rounded)")
        XCTAssertEqual(bytes.dropLast().allSatisfy { $0 == 0 }, true)
    }

    func testShortNotesKeepOneBytePerLevelAndClamp() {
        XCTAssertEqual(VoiceWaveform.bytes([0, 0.5, 1, 2, -1, .nan]), [0, 128, 255, 255, 0, 0])
        XCTAssertEqual(VoiceWaveform.bytes([]), [])
        XCTAssertNil(VoiceWaveform.base64([]))
    }

    func testBase64RoundTrip() throws {
        let base64 = try XCTUnwrap(VoiceWaveform.base64([0, 1]))
        XCTAssertEqual(base64, "AP8=")
        XCTAssertEqual(VoiceWaveform.decode(base64), [0, 1])
        let long = try XCTUnwrap(VoiceWaveform.base64((0..<1000).map { Float($0) / 999 }))
        XCTAssertEqual(Data(base64Encoded: long)?.count, 64, "never more than 64 bytes")
        XCTAssertNil(VoiceWaveform.decode("not base64!"))
        XCTAssertNil(VoiceWaveform.decode(nil))
    }

    func testBarsStretchFewSamplesAcrossTheWidth() {
        XCTAssertEqual(VoiceWaveformBars.stretch([0.1, 0.9], to: 4), [0.1, 0.1, 0.9, 0.9])
        XCTAssertEqual(VoiceWaveformBars.stretch([0.1, 0.9, 0.5], to: 2), [0.1, 0.9, 0.5], "more samples than bars: resampled later")
    }

    func testFileNameAndPurge() throws {
        var components = DateComponents()
        (components.year, components.month, components.day, components.hour, components.minute, components.second) = (2026, 10, 26, 14, 30, 12)
        let date = try XCTUnwrap(Calendar.current.date(from: components))
        XCTAssertEqual(VoiceNoteFiles.fileName(for: date), "voice-20261026-143012.aac")

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let old = directory.appendingPathComponent("old.aac")
        let fresh = directory.appendingPathComponent("fresh.aac")
        try Data("a".utf8).write(to: old)
        try Data("b".utf8).write(to: fresh)
        try FileManager.default.setAttributes([.modificationDate: Date().addingTimeInterval(-2 * 24 * 3600)], ofItemAtPath: old.path)
        VoiceNoteFiles.purge(in: directory)
        XCTAssertFalse(FileManager.default.fileExists(atPath: old.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: fresh.path))
    }
}

final class VoiceGestureTests: XCTestCase {
    func testThresholds() {
        XCTAssertEqual(VoiceGesture.outcome(.zero), .keep)
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: -99, height: 0)), .keep)
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: -100, height: 0)), .cancel)
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: 0, height: -79)), .keep)
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: 0, height: -80)), .lock)
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: 150, height: 120)), .keep, "right and down do nothing")
    }

    func testTheFurtherThresholdWins() {
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: -120, height: -82)), .cancel, "1.2 of cancel vs 1.03 of lock")
        XCTAssertEqual(VoiceGesture.outcome(CGSize(width: -101, height: -120)), .lock, "1.01 of cancel vs 1.5 of lock")
    }

    func testRelease() {
        XCTAssertEqual(VoiceGesture.release(CGSize(width: -30, height: -20)), .send)
        XCTAssertEqual(VoiceGesture.release(CGSize(width: -130, height: 0)), .cancel)
        XCTAssertEqual(VoiceGesture.release(CGSize(width: 0, height: -90)), .lock)
    }

    func testCancelHintFadesAsTheFingerSlides() {
        XCTAssertEqual(VoiceGesture.cancelHintOpacity(.zero), 1)
        XCTAssertEqual(VoiceGesture.cancelHintOpacity(CGSize(width: -50, height: 0)), 0.5, accuracy: 0.0001)
        XCTAssertEqual(VoiceGesture.cancelHintOpacity(CGSize(width: -200, height: 0)), 0)
        XCTAssertEqual(VoiceGesture.cancelHintOpacity(CGSize(width: 40, height: 0)), 1)
        XCTAssertEqual(VoiceGesture.lockProgress(CGSize(width: 0, height: -40)), 0.5, accuracy: 0.0001)
    }

    func testTap() {
        XCTAssertTrue(VoiceGesture.isTap(CGSize(width: 5, height: -6)))
        XCTAssertFalse(VoiceGesture.isTap(CGSize(width: 0, height: -20)))
    }
}

final class VoiceNoteMetaTests: XCTestCase {
    func testVoiceMetaJSON() throws {
        let meta = ShareMeta(files: [ShareMeta.File(index: 0, transcript: "ciao", durationMs: 4200, voice: true, waveform: "AP8=")])
        XCTAssertEqual(try meta.json(), #"{"files":[{"durationMs":4200,"index":0,"transcript":"ciao","voice":true,"waveform":"AP8="}]}"#)
        let whisper = ShareMeta(files: [ShareMeta.File(index: 0, durationMs: 900, voice: true, waveform: "AP8=")])
        XCTAssertEqual(try whisper.json(), #"{"files":[{"durationMs":900,"index":0,"voice":true,"waveform":"AP8="}]}"#,
                       "no transcript: the server runs Whisper")
    }

    func testPendingVoiceAttachmentMeta() {
        let url = URL(fileURLWithPath: "/tmp/voice-20261026-143012.aac")
        let note = PendingAttachment(url: url, name: "voice-20261026-143012.aac", mime: "audio/aac", kind: .audio, size: 10,
                                     transcript: "compra il latte", durationMs: 2500, voice: true, waveform: "AP8=")
        let file = note.metaFile(index: 0)
        XCTAssertEqual(file.voice, true)
        XCTAssertEqual(file.waveform, "AP8=")
        XCTAssertEqual(file.durationMs, 2500)
        XCTAssertEqual(file.transcript, "compra il latte")
        let plain = PendingAttachment(url: url, name: "song.aac", mime: "audio/aac", waveform: "AP8=")
        XCTAssertNil(plain.metaFile(index: 0).voice)
        XCTAssertNil(plain.metaFile(index: 0).waveform, "only voice notes carry a waveform")
    }

    func testOutgoingVoiceShare() throws {
        let share = OutgoingShare(shareId: "V1", caption: "",
                                  files: [OutgoingShare.File(fileName: "0-voice.aac", name: "voice-20261026-143012.aac", mime: "audio/aac",
                                                             kind: "audio", size: 99, durationMs: 4200, transcript: "ciao",
                                                             voice: true, waveform: "AP8=")],
                                  createdAt: Date(timeIntervalSince1970: 100))
        XCTAssertEqual(try share.meta.json(), #"{"files":[{"durationMs":4200,"index":0,"transcript":"ciao","voice":true,"waveform":"AP8="}]}"#)
        let bubble = share.localItem(ts: Date(timeIntervalSince1970: 100))
        XCTAssertEqual(bubble.attachments.map(\.kind), ["voice"])
        XCTAssertEqual(bubble.attachments[0].waveform, "AP8=")
        XCTAssertEqual(bubble.attachments[0].transcript, "ciao")
        XCTAssertTrue(bubble.attachments[0].isVoice)
        XCTAssertTrue(bubble.attachments[0].isFilePart)
        // Records written before voice notes existed still load.
        let old = #"{"fileName":"0-a.m4a","name":"a.m4a","mime":"audio/mp4","kind":"audio","size":3}"#
        let decoded = try JSONDecoder().decode(OutgoingShare.File.self, from: Data(old.utf8))
        XCTAssertFalse(decoded.isVoice)
        // And a voice record round-trips.
        let again = try JSONDecoder().decode(OutgoingShare.self, from: JSONEncoder().encode(share))
        XCTAssertEqual(again, share)
    }
}

final class VoiceBubbleDecodingTests: XCTestCase {
    private func decode(_ json: String) throws -> TimelineItem {
        try JSONDecoder().decode(TimelineItem.self, from: Data(json.utf8))
    }

    func testVoiceAttachment() throws {
        let item = try decode(#"""
        {"id":"tl_1","ts":1761480000000,"channel":"ios","role":"user","text":"",
         "attachments":[{"kind":"voice","mime":"audio/aac","mediaId":"m1","durationMs":4200,"waveform":"AP8=","transcript":"ciao Lucina"}],
         "meta":{"kind":"share","shareId":"S1"}}
        """#)
        let attachment = try XCTUnwrap(item.attachments.first)
        XCTAssertTrue(attachment.isVoice)
        XCTAssertTrue(attachment.isAudio)
        XCTAssertEqual(attachment.waveform, "AP8=")
        XCTAssertEqual(attachment.transcript, "ciao Lucina")
        XCTAssertEqual(VoiceWaveform.decode(attachment.waveform), [0, 1])
        XCTAssertEqual(BubbleEntry.entries(item.attachments).first?.fileIndex, 0)
    }

    func testLenientVoiceFields() throws {
        let item = try decode(#"""
        {"id":"tl_2","ts":1761480000000,"channel":"telegram","role":"user","text":"",
         "attachments":[{"kind":"VOICE","waveform":5,"transcript":["x"]}]}
        """#)
        let attachment = try XCTUnwrap(item.attachments.first)
        XCTAssertTrue(attachment.isVoice)
        XCTAssertNil(attachment.waveform)
        XCTAssertNil(attachment.transcript)
    }

    func testReplyMeta() throws {
        let reply = try decode(#"""
        {"id":"tl_3","ts":1761480001000,"channel":"ios","role":"lucina","text":"Va bene, domani alle 8.","replyTo":"tl_1",
         "meta":{"transcript":"ricordami di comprare il latte","voiceReply":true}}
        """#)
        XCTAssertEqual(reply.meta?.transcript, "ricordami di comprare il latte")
        XCTAssertEqual(reply.meta?.voiceReply, true)
        let odd = try decode(#"{"id":"tl_4","ts":1,"role":"lucina","text":"x","meta":{"voiceReply":"yes","transcript":7}}"#)
        XCTAssertNil(odd.meta?.voiceReply)
        XCTAssertNil(odd.meta?.transcript)
        // The cache keeps them.
        let cached = try JSONDecoder().decode(TimelineItem.self, from: JSONEncoder().encode(reply))
        XCTAssertEqual(cached.meta?.voiceReply, true)
        XCTAssertEqual(cached.meta?.transcript, "ricordami di comprare il latte")
    }

    func testStatusAttachmentTranscript() throws {
        let status = try JSONDecoder().decode(ShareStatus.self, from: Data(#"""
        {"stage":"thinking","attachments":[{"index":0,"kind":"voice","state":"read","transcript":"compra il latte"}]}
        """#.utf8))
        XCTAssertEqual(status.attachments.first?.transcript, "compra il latte")
    }
}

@MainActor
final class VoiceReplyTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_761_480_100)

    private func note(_ id: String = "tl_1") -> TimelineItem {
        TimelineItem(id: id, ts: now.addingTimeInterval(-10), channel: .ios, role: .user, text: "",
                     attachments: [TimelineAttachment(kind: "voice", mime: "audio/aac", durationMs: 3000)])
    }

    private func reply(_ id: String = "tl_2", to: String = "tl_1", voiceReply: Bool? = true, age: TimeInterval = 5) -> TimelineItem {
        var meta = TimelineMeta()
        meta.voiceReply = voiceReply
        return TimelineItem(id: id, ts: now.addingTimeInterval(-age), channel: .ios, role: .lucina, text: "**Fatto**, a domani.",
                            replyTo: to, meta: meta)
    }

    private func autoplay(_ item: TimelineItem, items: [TimelineItem]? = nil, enabled: Bool = true, foreground: Bool = true,
                          played: Set<String> = []) -> Bool {
        LucinaVoiceReplies.shouldAutoplay(item, in: items ?? [note(), item], enabled: enabled, foreground: foreground, played: played, now: now)
    }

    func testPlaysAFreshReplyToAVoiceNote() {
        XCTAssertTrue(autoplay(reply()))
        XCTAssertEqual(LucinaVoiceReplies.speech(for: reply()), "Fatto, a domani.", "no markdown in her voice")
    }

    func testNeverTwiceAndOnlyWhenWanted() {
        XCTAssertFalse(autoplay(reply(), played: ["tl_2"]))
        XCTAssertFalse(autoplay(reply(), enabled: false))
        XCTAssertFalse(autoplay(reply(), foreground: false))
        XCTAssertFalse(autoplay(reply(voiceReply: nil)))
        XCTAssertFalse(autoplay(reply(voiceReply: false)))
        XCTAssertFalse(autoplay(reply(age: 600)), "an old reply loaded later stays quiet")
    }

    func testOnlyRepliesToVoiceNotes() {
        let text = TimelineItem(id: "tl_1", ts: now, channel: .ios, role: .user, text: "ciao")
        XCTAssertFalse(autoplay(reply(), items: [text, reply()]))
        XCTAssertFalse(autoplay(reply(to: "missing")))
    }

    func testDefaultsToOn() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "voice-reply-tests-\(UUID().uuidString)"))
        XCTAssertTrue(LucinaVoiceReplies.isEnabled(defaults))
        defaults.set(false, forKey: LucinaVoiceReplies.settingKey)
        XCTAssertFalse(LucinaVoiceReplies.isEnabled(defaults))
    }
}

// MARK: - The mic button never records or sends what the owner did not mean to

@MainActor
private final class FakeMeter: VoiceMeter {
    var state: MemoRecorder.State = .recording
    var elapsed: TimeInterval = 3
    var levels: [Float] = []
    var levelHistory: [Float] = []
    var isActive = true
    var error: String?
}

/// A fake recorder and chat that models takes like the real backend: every `start` is a take with its own file; a
/// take that is discarded (or replaced) before its recorder comes up deletes its file and reports false.
/// `leftThePhone` counts every moment audio could leave: only `deliver` may raise it.
@MainActor
private final class FakeBackend: VoiceNoteBackend {
    let fakeMeter = FakeMeter()
    var isReady = true
    var micPermission = VoiceMicPermission.granted
    var meter: (any VoiceMeter)? { fakeMeter }
    var accepts = true
    /// The next `start` waits until `releaseStart()` (the recorder is slow to start).
    var holdNextStart = false
    private var gate: CheckedContinuation<Void, Never>?
    private var released = false
    private var counter = 0
    private var activeURL: URL?
    private(set) var startedURLs: [URL] = []
    private(set) var deletedURLs: [URL] = []
    private(set) var discarded = 0
    private(set) var leftThePhone = 0
    private(set) var delivered: [VoiceNote] = []

    func requestPermission() {}
    func silenceAudio() {}
    func start(onProblem: @escaping (String) -> Void) async -> Bool {
        counter += 1
        let mine = counter
        let url = URL(fileURLWithPath: "take-\(mine).aac")
        startedURLs.append(url)
        if holdNextStart, !released {
            holdNextStart = false
            await withCheckedContinuation { gate = $0 }
        }
        guard mine == counter else {
            deletedURLs.append(url)
            return false
        }
        activeURL = url
        fakeMeter.isActive = true
        return true
    }
    /// Works before or after `start` is waiting.
    func releaseStart() { released = true; gate?.resume(); gate = nil }
    func finish() -> VoiceNote? {
        fakeMeter.isActive = false
        defer { activeURL = nil }
        return activeURL.map { VoiceNote(url: $0, duration: 3) }
    }
    func discard() {
        counter += 1
        fakeMeter.isActive = false
        if let activeURL { deletedURLs.append(activeURL) }
        activeURL = nil
        discarded += 1
    }
    func deliver(_ note: VoiceNote, onFailure: @escaping (String) -> Void) -> Bool {
        guard accepts else { return false }
        leftThePhone += 1
        delivered.append(note)
        return true
    }
}

/// A recorder that needs no microphone; `gate` models the permission prompt that holds `start` up.
@MainActor
private final class FakeRecorder: VoiceNoteRecording {
    var state: MemoRecorder.State = .idle
    var elapsed: TimeInterval = 0
    var levels: [Float] = []
    var levelHistory: [Float] = []
    var error: String?
    var isActive: Bool { state != .idle }
    var holdStart = false
    private var gate: CheckedContinuation<Void, Never>?
    private var released = false
    private(set) var started = 0
    private(set) var discarded = 0
    private(set) var stopped = 0

    func start() async {
        started += 1
        if holdStart, !released {
            holdStart = false
            await withCheckedContinuation { gate = $0 }
        }
        state = .recording
    }
    func release() { released = true; gate?.resume(); gate = nil }
    func stop() -> FinishedRecording? {
        stopped += 1
        state = .idle
        return FinishedRecording(clientId: "c\(started)", url: URL(fileURLWithPath: "rec-\(started).aac"), startedAt: Date(), duration: 3)
    }
    func discard() { discarded += 1; state = .idle }
}

@MainActor
private final class FakeChat: VoiceNoteChat {
    let recorder = FakeRecorder()
    var voiceRecorder: any VoiceNoteRecording { recorder }
    private(set) var uploads: [VoiceNote] = []
    func takeReply() -> TimelineItem? { nil }
    func beginReply(_ item: TimelineItem) -> Bool { true }
    func uploadVoiceNote(_ note: VoiceNote, replyTo: String?) async -> Bool {
        uploads.append(note)
        return true
    }
}

@MainActor
final class StoreVoiceBackendTests: XCTestCase {
    private var chat: FakeChat!
    private var backend: StoreVoiceBackend!

    override func setUp() {
        super.setUp()
        chat = FakeChat()
        backend = StoreVoiceBackend(chat: chat)
    }

    func testRecordingNeverUploadsAndOnlyDeliverDoes() async throws {
        let started = await backend.start { _ in }
        XCTAssertTrue(started)
        let note = try XCTUnwrap(backend.finish())
        XCTAssertTrue(chat.uploads.isEmpty, "start and finish upload nothing (and the chat seam has no voice socket)")
        XCTAssertTrue(backend.deliver(note) { _ in })
        await Task.yield()
        XCTAssertEqual(chat.uploads.count, 1)
    }

    func testATakeCancelledWhileStartingIsDiscardedWhenItLandsLate() async {
        chat.recorder.holdStart = true
        let start = Task { await self.backend.start { _ in } }
        await Task.yield()
        backend.discard()
        chat.recorder.release()
        let started = await start.value
        XCTAssertFalse(started)
        XCTAssertFalse(chat.recorder.isActive, "the late recording did not survive its cancel")
        XCTAssertEqual(chat.recorder.discarded, 1)
    }

    func testARunningRecorderIsNeverAdopted() async {
        chat.recorder.state = .recording
        let started = await backend.start { _ in }
        XCTAssertTrue(started)
        XCTAssertEqual(chat.recorder.discarded, 1, "the leftover was thrown away, not handed to the new note")
        XCTAssertEqual(chat.recorder.started, 1)
    }

    func testWithoutAChatNothingIsReady() {
        let none = StoreVoiceBackend(chat: FakeChat())
        // The chat is held weakly: once it is gone the backend is not ready and takes nothing.
        XCTAssertFalse(none.isReady)
        XCTAssertFalse(none.deliver(VoiceNote(url: URL(fileURLWithPath: "x.aac"), duration: 1)) { _ in })
    }
}

@MainActor
final class VoiceNotePrivacyTests: XCTestCase {
    private var backend: FakeBackend!
    private var voice: VoiceNoteController!
    private var events: [(String, [String: Any])] = []
    private var clock = Date(timeIntervalSince1970: 1_800_000_000)
    private let cap = VoiceNote.maxDuration - VoiceNoteController.capMargin

    override func setUp() {
        super.setUp()
        backend = FakeBackend()
        voice = VoiceNoteController(backend: backend)
        events = []
        voice.log = { [unowned self] in events.append(($0, $1)) }
        voice.now = { [unowned self] in clock }
    }

    private func reasons(_ type: String) -> [String] {
        events.filter { $0.0 == type }.compactMap { $0.1["reason"] as? String }
    }

    private func later(_ seconds: TimeInterval) { clock = clock.addingTimeInterval(seconds) }

    /// Lets the start task run up to where it waits for the recorder.
    private func settle() async {
        for _ in 0..<5 { await Task.yield() }
    }

    /// Finger down, recorder running (holding).
    private func hold() async {
        voice.touchChanged(.zero)
        await voice.startTask?.value
        XCTAssertEqual(voice.phase, .holding)
    }

    /// Holding, then locked by sliding up.
    private func lockBySlidingUp() async {
        await hold()
        voice.touchChanged(CGSize(width: 0, height: -90))
        XCTAssertEqual(voice.phase, .locked)
        XCTAssertEqual(voice.lockReason, .slideUp)
        voice.touchEnded(CGSize(width: 0, height: -90))
    }

    /// Holding, then the system cancels the touch while the app stays in the foreground.
    private func lockBySystemCancel() async {
        await hold()
        voice.touchCancelled()
        XCTAssertEqual(voice.phase, .locked)
        XCTAssertEqual(voice.lockReason, .systemCancel)
    }

    private func assertNothingSent(file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(backend.delivered.isEmpty, "nothing was sent", file: file, line: line)
        XCTAssertEqual(backend.leftThePhone, 0, "no audio left the phone", file: file, line: line)
    }

    // MARK: Leaving the foreground

    func testCancelAfterGoingToTheBackgroundDiscards() async {
        await hold()
        voice.sceneChanged(.background)
        voice.touchCancelled()
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNil(voice.draft, "nothing kept")
        XCTAssertEqual(backend.discarded, 1)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.cancel"), ["background"])
    }

    func testCancelThenBackgroundInTheSameMomentDiscards() async {
        await hold()
        voice.sceneChanged(.inactive)
        voice.touchCancelled()
        XCTAssertEqual(voice.lockReason, .systemCancel, "inactive alone is not leaving")
        later(0.046)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.cancel"), ["system_cancel_leaving"])
    }

    func testBackgroundLongAfterTheCancelStopsToDraft() async {
        await hold()
        voice.sceneChanged(.inactive)
        voice.touchCancelled()
        later(30)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNotNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.stop_to_draft"), ["background"])
    }

    func testCancelInTheForegroundLocksAsSystemCancel() async {
        await lockBySystemCancel()
        voice.sceneChanged(.inactive)
        XCTAssertEqual(voice.phase, .locked, "Control Center: still locked")
        XCTAssertEqual(backend.discarded, 0)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.lock"), ["system_cancel"])
        XCTAssertEqual(events.first?.0, "voice.start")
    }

    func testBackgroundWhileHoldingDiscards() async {
        await hold()
        voice.sceneChanged(.inactive)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNil(voice.draft)
        XCTAssertEqual(backend.discarded, 1)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.cancel"), ["background"])
    }

    func testBackgroundWhileStartingDiscardsWhenTheRecorderComesUp() async {
        backend.holdNextStart = true
        voice.touchChanged(.zero)
        await settle()
        XCTAssertEqual(voice.phase, .starting)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .idle)
        backend.releaseStart()
        await voice.startTask?.value
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.deletedURLs, backend.startedURLs, "the take that came up late is thrown away, file and all")
        XCTAssertNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.cancel"), ["background"])
    }

    func testCancelWhileStartingThenLeavingNeverLocks() async {
        backend.holdNextStart = true
        voice.touchChanged(.zero)
        await settle()
        voice.sceneChanged(.inactive)
        voice.touchCancelled()
        voice.sceneChanged(.background)
        backend.releaseStart()
        await voice.startTask?.value
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.discarded, 1)
        XCTAssertNil(voice.draft)
        assertNothingSent()
    }

    func testSystemCancelWhileStartingLocksWhenTheRecorderIsUpInTheForeground() async {
        backend.holdNextStart = true
        voice.touchChanged(.zero)
        await settle()
        voice.touchCancelled()
        backend.releaseStart()
        await voice.startTask?.value
        XCTAssertEqual(voice.lockReason, .systemCancel, "in the foreground it locks when the recorder is up")
        XCTAssertNil(voice.draft)
        assertNothingSent()
    }

    func testBackgroundWhileSystemCancelLockedStopsToDraft() async {
        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNotNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.stop_to_draft"), ["background"])
    }

    func testBackgroundWhileSlideUpLockedKeepsRecording() async {
        await lockBySlidingUp()
        voice.sceneChanged(.inactive)
        voice.sceneChanged(.background)
        XCTAssertEqual(voice.phase, .locked)
        XCTAssertEqual(voice.lockReason, .slideUp)
        XCTAssertNil(voice.draft)
        XCTAssertEqual(backend.discarded, 0)
        assertNothingSent()
    }

    // MARK: The cap

    func testCapWhileSlideUpLockedStopsToDraftNotSent() async {
        await lockBySlidingUp()
        backend.fakeMeter.elapsed = cap
        XCTAssertTrue(voice.watchdogTick())
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNotNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.stop_to_draft"), ["cap"])
    }

    func testCapWhileSystemCancelLockedStopsToDraft() async {
        await lockBySystemCancel()
        backend.fakeMeter.elapsed = cap
        XCTAssertTrue(voice.watchdogTick())
        XCTAssertNotNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.stop_to_draft"), ["cap"])
    }

    func testTheCapIsTenSecondsBeforeTheServersLimit() {
        XCTAssertEqual(cap, 590)
    }

    func testBelowTheCapTheWatchdogLeavesItAlone() async {
        await lockBySlidingUp()
        backend.fakeMeter.elapsed = cap - 1
        XCTAssertFalse(voice.watchdogTick())
        XCTAssertEqual(voice.phase, .locked)
    }

    func testRecorderThatDiedByItselfIsDroppedNotSent() async {
        await lockBySlidingUp()
        backend.fakeMeter.isActive = false
        backend.fakeMeter.error = "audio reset"
        XCTAssertTrue(voice.watchdogTick())
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(voice.error, "audio reset")
        XCTAssertNil(voice.draft)
        assertNothingSent()
    }

    // MARK: Sending

    func testReleaseWhileHoldingSends() async {
        await hold()
        voice.touchEnded(.zero)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.delivered.count, 1)
        XCTAssertEqual(reasons("voice.send"), ["release"])
    }

    func testReleaseWhileStartingSendsWhenTheRecorderComesUp() async {
        backend.holdNextStart = true
        voice.touchChanged(.zero)
        await settle()
        voice.touchEnded(.zero)
        XCTAssertEqual(backend.leftThePhone, 0)
        backend.releaseStart()
        await voice.startTask?.value
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.delivered.count, 1)
        XCTAssertEqual(reasons("voice.send"), ["release"])
    }

    func testTapOnLockedSendSends() async {
        await lockBySlidingUp()
        voice.touchChanged(.zero)
        voice.touchEnded(.zero)
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.delivered.count, 1)
        XCTAssertEqual(reasons("voice.lock"), ["slide_up"])
        XCTAssertEqual(reasons("voice.send"), ["tap"])
    }

    func testVoiceOverLockAndSend() async {
        voice.accessibilityToggle()
        await voice.startTask?.value
        XCTAssertEqual(voice.phase, .locked)
        XCTAssertEqual(voice.lockReason, .voiceover)
        voice.accessibilityToggle()
        XCTAssertEqual(backend.delivered.count, 1)
        XCTAssertEqual(reasons("voice.send"), ["voiceover"])
    }

    // MARK: Nothing leaves the phone before an owner's send

    func testAudioLeavesOnlyOnAnOwnersSend() async {
        // Recording, locking, cancelling, drafting and the background send nothing.
        await lockBySlidingUp()
        XCTAssertEqual(backend.leftThePhone, 0)
        voice.cancel()
        await hold()
        voice.touchEnded(CGSize(width: -150, height: 0))
        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        XCTAssertNotNil(voice.draft)
        XCTAssertEqual(backend.leftThePhone, 0)
        // The owner sends the draft: that is the one moment.
        voice.sendDraft()
        XCTAssertEqual(backend.leftThePhone, 1)
        XCTAssertNil(voice.draft)
    }

    // MARK: Drafts

    func testDraftIsSentOrDiscardedOnlyByTheOwner() async {
        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        XCTAssertNotNil(voice.draft)
        voice.sendDraft()
        XCTAssertNil(voice.draft)
        XCTAssertEqual(backend.delivered.count, 1)

        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        voice.discardDraft()
        XCTAssertNil(voice.draft)
        XCTAssertEqual(backend.delivered.count, 1)
        XCTAssertEqual(reasons("voice.cancel"), ["trash"])
    }

    func testDraftStaysWhenTheChatDidNotTakeIt() async {
        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        backend.accepts = false
        voice.sendDraft()
        XCTAssertNotNil(voice.draft, "kept until the chat accepted it")
        XCTAssertNotNil(voice.error)
        XCTAssertTrue(reasons("voice.send").isEmpty)
        backend.accepts = true
        voice.sendDraft()
        XCTAssertNil(voice.draft)
        XCTAssertEqual(backend.delivered.count, 1)
    }

    func testSendWithNoChatKeepsTheNoteAsDraft() async {
        await hold()
        backend.accepts = false
        voice.touchEnded(.zero)
        XCTAssertNotNil(voice.draft)
        XCTAssertNotNil(voice.error)
        XCTAssertTrue(reasons("voice.send").isEmpty)
    }

    func testSignOutDiscardsARecordingAndTheDraft() async {
        await lockBySlidingUp()
        voice.discardAll()
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertEqual(backend.discarded, 1)
        await lockBySystemCancel()
        later(30)
        voice.sceneChanged(.background)
        XCTAssertNotNil(voice.draft)
        voice.discardAll()
        XCTAssertNil(voice.draft)
        assertNothingSent()
    }

    // MARK: Every take owns its recording

    func testADiscardedTakeNeverBecomesTheNextNote() async {
        backend.holdNextStart = true
        voice.touchChanged(.zero)
        await settle()
        let first = backend.startedURLs[0]
        voice.sceneChanged(.background)          // cancelled while the recorder is still coming up
        XCTAssertEqual(voice.phase, .idle)
        voice.touchChanged(.zero)                // the owner presses again
        XCTAssertEqual(voice.phase, .starting)
        let second = voice.startTask
        await settle()
        XCTAssertEqual(backend.startedURLs, [first], "the new take waits for the old one to finish")
        backend.releaseStart()                   // the first take lands late
        await second?.value
        XCTAssertEqual(voice.phase, .holding)
        XCTAssertEqual(backend.deletedURLs, [first], "the first take's file is deleted")
        voice.touchEnded(.zero)
        XCTAssertEqual(backend.delivered.map(\.url), [backend.startedURLs[1]], "the note is the second take's audio")
        XCTAssertNotEqual(backend.delivered.first?.url, first)
    }

    // MARK: A paused recording

    func testAPausedRecordingStopsToADraftOnTheWallClock() async {
        await lockBySlidingUp()
        backend.fakeMeter.state = .paused        // an interruption: `elapsed` stands still
        backend.fakeMeter.elapsed = 12
        later(cap - 1)
        XCTAssertFalse(voice.watchdogTick())
        later(2)
        XCTAssertTrue(voice.watchdogTick())
        XCTAssertEqual(voice.phase, .idle)
        XCTAssertNotNil(voice.draft)
        assertNothingSent()
        XCTAssertEqual(reasons("voice.stop_to_draft"), ["cap"])
    }
}
