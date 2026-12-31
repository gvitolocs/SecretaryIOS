import AVFoundation
import CoreMedia
import SwiftUI
import UIKit
import UIKit.UIGestureRecognizerSubclass

// The picture and the touch, with no web view anywhere: H.264 goes from the rcdp.v2 socket straight into an
// `AVSampleBufferDisplayLayer` (the hardware decoder CoreMedia picks), and every gesture becomes one input
// event at the normalized point it landed on her screen. While the stream is not up — her phone asleep, watch
// mode, a codec that will not start — the same view shows the backend's last PNG, so it is never a black
// rectangle.
//
// Two clocks matter. The display layer is given no timebase and is never told to play: every sample carries the
// CoreMedia attachment that puts it on the screen the moment it arrives, so a stall can never leave a queue of
// frames to catch up on. The input clock is the session's sequence counter, which the sandbox checks; a gap
// there is the session's to repair, not this view's.
//
// The keyboard is the other half of the contract. The hidden responder under this view becomes first responder
// only when the owner asked for the keyboard — a tap on her screen is a click, never a text field.

// MARK: - Keys the iPhone keyboard does not have

enum RemoteKeyCommand: Sendable {
    /// The iPhone's clipboard, into her machine.
    case paste
    /// Her clipboard, into the iPhone.
    case copy
    case done
    case nav(RcdpAndroidNav)
}

/// The bar above the software keyboard: `Esc Tab Ctrl Cmd ← ↑ ↓ → Paste Copy Done` on her desktop,
/// `Back Home Recents Esc Enter Paste Done` on her phone. `Ctrl` and `Cmd` latch — down until tapped again —
/// so a chord can span two taps.
@MainActor
final class RemoteKeyBar: UIInputView {
    private static let barHeight: CGFloat = 44
    private static let idleBackground = UIColor(white: 0.5, alpha: 0.22)

    private let row = UIStackView()
    private let scroller = UIScrollView()
    private var actions: [Int: @MainActor () -> Void] = [:]
    private var latches: [String: UIButton] = [:]

    init(phone: Bool, owner: RemoteKeyboardInputView) {
        super.init(frame: .zero, inputViewStyle: .keyboard)
        allowsSelfSizing = true

        scroller.showsHorizontalScrollIndicator = false
        scroller.alwaysBounceHorizontal = true
        scroller.keyboardDismissMode = .none
        scroller.translatesAutoresizingMaskIntoConstraints = false
        addSubview(scroller)
        heightAnchor.constraint(equalToConstant: Self.barHeight).isActive = true
        NSLayoutConstraint.activate([
            scroller.topAnchor.constraint(equalTo: topAnchor),
            scroller.leadingAnchor.constraint(equalTo: leadingAnchor),
            scroller.trailingAnchor.constraint(equalTo: trailingAnchor),
            scroller.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        row.axis = .horizontal
        row.spacing = 4
        row.alignment = .center
        row.translatesAutoresizingMaskIntoConstraints = false
        scroller.addSubview(row)
        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: scroller.contentLayoutGuide.topAnchor),
            row.bottomAnchor.constraint(equalTo: scroller.contentLayoutGuide.bottomAnchor),
            row.leadingAnchor.constraint(equalTo: scroller.contentLayoutGuide.leadingAnchor, constant: 6),
            row.trailingAnchor.constraint(equalTo: scroller.contentLayoutGuide.trailingAnchor, constant: -6),
            row.heightAnchor.constraint(equalTo: scroller.frameLayoutGuide.heightAnchor),
        ])

        // Weak: the bar is the responder's accessory view, and a closure that held the responder would keep
        // the two of them alive with nothing left to show.
        if phone {
            // Waydroid has no keyboard of its own; these three are how you get out of anything.
            add(symbol: "chevron.backward", name: "Back") { [weak owner] in owner?.command(.nav(.back)) }
            add(symbol: "house", name: "Home") { [weak owner] in owner?.command(.nav(.home)) }
            add(symbol: "square.on.square", name: "Recents") { [weak owner] in owner?.command(.nav(.recents)) }
            add(title: "Esc") { [weak owner] in owner?.tap("escape") }
            add(title: "Enter") { [weak owner] in owner?.tap("return") }
        } else {
            add(title: "Esc") { [weak owner] in owner?.tap("escape") }
            add(title: "Tab") { [weak owner] in owner?.tap("tab") }
            add(title: "Ctrl", latch: "ctrl") { [weak owner] in owner?.latch("ctrl") }
            add(title: "Cmd", latch: "super") { [weak owner] in owner?.latch("super") }
            add(symbol: "arrow.left", name: "Left arrow") { [weak owner] in owner?.tap("left") }
            add(symbol: "arrow.up", name: "Up arrow") { [weak owner] in owner?.tap("up") }
            add(symbol: "arrow.down", name: "Down arrow") { [weak owner] in owner?.tap("down") }
            add(symbol: "arrow.right", name: "Right arrow") { [weak owner] in owner?.tap("right") }
        }
        add(title: "Paste") { [weak owner] in owner?.command(.paste) }
        add(title: "Copy") { [weak owner] in owner?.command(.copy) }
        add(title: "Done") { [weak owner] in owner?.command(.done) }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    /// Lights the latched modifiers, and nothing else.
    func refresh(latched: [String]) {
        for (name, button) in latches { paint(button, on: latched.contains(name)) }
    }

    private func add(title: String, latch: String? = nil, _ action: @escaping @MainActor () -> Void) {
        let button = Self.makeButton(title: title, image: nil)
        wire(button, action)
        if let latch { latches[latch] = button }
        paint(button, on: false)
    }

    private func add(symbol: String, name: String, _ action: @escaping @MainActor () -> Void) {
        let button = Self.makeButton(title: "", image: UIImage(systemName: symbol))
        button.accessibilityLabel = name
        wire(button, action)
        paint(button, on: false)
    }

    private func wire(_ button: UIButton, _ action: @escaping @MainActor () -> Void) {
        button.tag = actions.count + 1
        actions[button.tag] = action
        button.addTarget(self, action: #selector(pressed(_:)), for: .touchUpInside)
        row.addArrangedSubview(button)
    }

    private func paint(_ button: UIButton, on: Bool) {
        guard var config = button.configuration else { return }
        config.background.backgroundColor = on ? button.tintColor : Self.idleBackground
        config.baseForegroundColor = on ? .white : .label
        button.configuration = config
    }

    private static func makeButton(title: String, image: UIImage?) -> UIButton {
        var config = UIButton.Configuration.bordered()
        config.title = title
        config.image = image
        config.cornerStyle = .fixed
        config.background.cornerRadius = 6
        config.contentInsets = NSDirectionalEdgeInsets(top: 7, leading: 10, bottom: 7, trailing: 10)
        let button = UIButton(configuration: config)
        // A configuration has no minimum size, and a key a thumb has to find is never smaller than the
        // touch target Apple asks for.
        button.translatesAutoresizingMaskIntoConstraints = false
        button.widthAnchor.constraint(greaterThanOrEqualToConstant: 40).isActive = true
        button.heightAnchor.constraint(greaterThanOrEqualToConstant: 32).isActive = true
        return button
    }

    @objc private func pressed(_ sender: UIButton) {
        actions[sender.tag]?()
    }
}

// MARK: - The hidden responder

/// The only thing in the app that holds the software keyboard for her screen. It is 1x1 pt and draws nothing;
/// what the owner types lands in `insertText`, and the keys the iPhone keyboard has no room for come from
/// `RemoteKeyBar`, its accessory view.
@MainActor
final class RemoteKeyboardInputView: UIView, UIKeyInput {
    var onCommit: (@MainActor (String) -> Void)?
    var onKey: (@MainActor (String, Bool, [String]) -> Void)?
    var onCommand: (@MainActor (RemoteKeyCommand) -> Void)?
    var onLatched: (@MainActor ([String]) -> Void)?

    /// Down until tapped up again, so Ctrl+C can be two taps.
    private(set) var latched: [String] = []
    /// Which bar sits above the keyboard: her desktop's keys or her phone's.
    var phone = false {
        didSet {
            guard phone != oldValue else { return }
            bar = nil
            if isFirstResponder { reloadInputViews() }
        }
    }

    private var bar: RemoteKeyBar?

    override var canBecomeFirstResponder: Bool { true }
    override var inputView: UIView? { nil }
    override var inputAccessoryView: UIView? {
        if bar == nil { bar = RemoteKeyBar(phone: phone, owner: self) }
        return bar
    }

    var hasText: Bool { false }

    /// Typing: one commit, or — while a modifier is latched — the key names that can carry it. A newline is Enter.
    func insertText(_ textToInsert: String) {
        guard !textToInsert.isEmpty else { return }
        guard !latched.isEmpty else {
            let lines = textToInsert.split(separator: "\n", omittingEmptySubsequences: false)
            for (index, line) in lines.enumerated() {
                if index > 0 { tap("return") }
                if !line.isEmpty { onCommit?(String(line)) }
            }
            return
        }
        var committed = ""
        for character in textToInsert where character != "\n" {
            if character.isLetter || character.isNumber {
                if !committed.isEmpty { onCommit?(committed); committed = "" }
                tap(String(character).lowercased())
            } else {
                committed.append(character)
            }
        }
        if !committed.isEmpty { onCommit?(committed) }
    }

    func deleteBackward() { tap("backspace") }

    /// A hardware keyboard: only the keys `insertText` never reports, so text keys stay with `insertText` and
    /// nothing is sent twice.
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key, let name = Self.keyName(for: key) else { continue }
            handled = true
            onKey?(name, true, Self.modifiers(of: key) + latched)
        }
        if !handled { super.pressesBegan(presses, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key, let name = Self.keyName(for: key) else { continue }
            handled = true
            onKey?(name, false, Self.modifiers(of: key) + latched)
        }
        if !handled { super.pressesEnded(presses, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        for press in presses {
            guard let key = press.key, let name = Self.keyName(for: key) else { continue }
            onKey?(name, false, Self.modifiers(of: key) + latched)
        }
    }

    /// The names Cua reads. Anything else (letters, digits, punctuation) belongs to `insertText`.
    static func keyName(for key: UIKey) -> String? {
        switch key.keyCode {
        case .keyboardEscape: return "escape"
        case .keyboardTab: return "tab"
        case .keyboardReturnOrEnter: return "return"
        case .keyboardDeleteOrBackspace: return "backspace"
        case .keyboardDeleteForward: return "forwarddelete"
        case .keyboardLeftArrow: return "left"
        case .keyboardRightArrow: return "right"
        case .keyboardUpArrow: return "up"
        case .keyboardDownArrow: return "down"
        case .keyboardHome: return "home"
        case .keyboardEnd: return "end"
        case .keyboardPageUp: return "pageup"
        case .keyboardPageDown: return "pagedown"
        default: return nil
        }
    }

    /// `UIKey`'s flags in the order the sandbox lists them.
    static func modifiers(of key: UIKey) -> [String] {
        var out: [String] = []
        let flags = key.modifierFlags
        if flags.contains(.control) { out.append("ctrl") }
        if flags.contains(.alternate) { out.append("alt") }
        if flags.contains(.command) { out.append("super") }
        if flags.contains(.shift) { out.append("shift") }
        return out
    }

    func tap(_ name: String) {
        onKey?(name, true, latched)
        onKey?(name, false, latched)
    }

    func latch(_ name: String) {
        if let at = latched.firstIndex(of: name) {
            latched.remove(at: at)
        } else {
            latched.append(name)
        }
        bar?.refresh(latched: latched)
        onLatched?(latched)
    }

    /// The keyboard is going away: a chord left half-pressed must not follow it into the next screen.
    func releaseLatches() {
        guard !latched.isEmpty else { return }
        latched = []
        bar?.refresh(latched: latched)
        onLatched?(latched)
    }

    func command(_ command: RemoteKeyCommand) { onCommand?(command) }
}

// MARK: - One finger on her phone

/// One finger, from the moment it lands: her phone gets down, move and up as they happen, so a tap is not held
/// back for a second one, a hold is a hold and a swipe is a swipe. A second finger ends it (`cancelled`): two
/// fingers zoom and pan the picture, and must not leave a finger resting on her screen.
final class RemoteFingerGesture: UIGestureRecognizer {
    private weak var finger: UITouch?

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        guard finger == nil, touches.count == 1, let first = touches.first else {
            state = state == .possible ? .failed : .cancelled
            return
        }
        finger = first
        state = .began
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let finger, touches.contains(finger) else { return }
        state = .changed
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let finger, touches.contains(finger) else { return }
        state = .ended
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        state = .cancelled
    }

    override func location(in view: UIView?) -> CGPoint {
        finger?.location(in: view) ?? super.location(in: view)
    }

    override func reset() {
        super.reset()
        finger = nil
    }
}

// MARK: - The screen

@MainActor
final class RemoteScreenView: UIView, UIGestureRecognizerDelegate {
    /// One microsecond per tick: nothing is paced on this clock (every sample asks to be shown at once), so
    /// the numbers only have to keep rising for CoreMedia to accept them in order.
    private static let timescale: Int32 = 1_000_000
    private static let maxZoom: CGFloat = 4.0
    private static let fittedLimit: CGFloat = 1.001
    private static let moveInterval: TimeInterval = 1.0 / 60.0

    private let display = AVSampleBufferDisplayLayer()
    private let poster = UIImageView()
    private let keys = RemoteKeyboardInputView()

    private weak var session: RcdpSession?
    private var format: CMFormatDescription?
    private var sps: [UInt8] = []
    private var pps: [UInt8] = []
    /// A mid-stream frame before the next keyframe carries nothing a fresh decoder can start from.
    private var awaitingKeyframe = true
    private var videoOn = false
    private var renderTick: Int64 = 0
    private var askedForKeyframe = Date.distantPast

    private var dragging = false
    private var dragPoint: CGPoint?
    private var twoFingers = false
    private var pinchFrom: CGFloat = 1
    private var lastMove = Date.distantPast
    private var lastTranslation = CGPoint.zero
    private var haptics = UIImpactFeedbackGenerator(style: .medium)

    /// 1.0…4.0, around the middle of the picture.
    private(set) var zoomScale: CGFloat = 1
    private var zoomShift = CGSize.zero

    var onZoom: (@MainActor (CGFloat) -> Void)?
    var onKeyboardChanged: (@MainActor (Bool) -> Void)?

    var keyboardOpen = false {
        didSet {
            guard keyboardOpen != oldValue else { return }
            applyKeyboard()
        }
    }

    var phone = false {
        didSet {
            guard phone != oldValue else { return }
            keys.phone = phone
            applyTouchStyle()
        }
    }

    /// Her desktop's gestures (clicks, right clicks, a dragged pointer) and her phone's one finger.
    private var desktopGestures: [UIGestureRecognizer] = []
    private let finger = RemoteFingerGesture()
    private let drag = UIPanGestureRecognizer()

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isUserInteractionEnabled = true
        clipsToBounds = true

        display.videoGravity = .resizeAspect
        // The picture moves with the frame it is handed: no implicit animation under a pinch or a rotation.
        display.actions = ["bounds": NSNull(), "position": NSNull()]
        layer.addSublayer(display)

        poster.contentMode = .scaleAspectFit
        poster.isUserInteractionEnabled = false
        poster.isHidden = true
        addSubview(poster)

        // A plain view draws nothing, and UIKit will not hand the keyboard to a hidden one — so it is small,
        // not invisible.
        keys.isUserInteractionEnabled = false
        keys.phone = phone
        addSubview(keys)

        addGestures()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    /// The session and this view belong to each other: her pictures come in here, taps and keys go out there.
    /// The sink is stamped with this view's identity, because a replacement can be installed before the view
    /// it replaces is dismantled.
    func attach(_ session: RcdpSession) {
        self.session = session
        keys.phone = phone
        session.onPicture = { [weak self] picture in self?.present(picture) }
        session.onPictureOwner = ObjectIdentifier(self)
        keys.onCommit = { [weak self] text in self?.session?.text(text) }
        keys.onKey = { [weak self] name, down, modifiers in self?.session?.key(name, down: down, modifiers: modifiers) }
        keys.onCommand = { [weak self] command in self?.run(command) }
    }

    /// Going away: the session keeps no reference to a view that will never draw again — but only its own sink,
    /// which a newer view may already have taken over.
    func detach() {
        if session?.onPictureOwner == ObjectIdentifier(self) {
            session?.onPicture = nil
            session?.onPictureOwner = nil
        }
        if keys.isFirstResponder { keys.resignFirstResponder() }
        session = nil
    }

    func resetZoom() {
        applyZoom(1, shift: .zero)
    }

    // MARK: Picture

    private func present(_ picture: RcdpPicture) {
        switch picture {
        case .reset:
            resetDecoder()
        case let .video(frame):
            present(video: frame)
        case let .still(image):
            present(poster: image)
        }
    }

    private func present(poster image: UIImage) {
        resetDecoder()
        videoOn = false
        poster.image = image
        poster.isHidden = false
        display.isHidden = true
        setNeedsLayout()
    }

    private func present(video frame: RcdpVideoFrame) {
        guard frame.codec == "h264" else { return }
        let renderer = display.sampleBufferRenderer
        if renderer.status == .failed { recover() }

        let sets = RcdpH264.parameterSets(frame.payload)
        if let sps = sets.sps, let pps = sets.pps, sps != self.sps || pps != self.pps {
            store(sps: sps, pps: pps)
        }
        if frame.keyframe {
            if format == nil {
                // A keyframe whose parameter sets the decoder will not take: her next one is the only way
                // back to a picture, and the wait below would otherwise be forever.
                askForKeyframe(force: true)
            } else {
                awaitingKeyframe = false
            }
        }
        guard !awaitingKeyframe, let format else { return }

        let avcc = RcdpH264.avcc(annexB: frame.payload)
        guard avcc.count > 4, renderer.isReadyForMoreMediaData else {
            // The layer is full: dropping frames is the only sane move, and a fresh keyframe follows.
            if !avcc.isEmpty { askForKeyframe() }
            return
        }
        renderTick += 1
        let at = CMTime(value: renderTick, timescale: Self.timescale)
        guard let sample = Self.sample(avcc: avcc, format: format, at: at) else { return }
        renderer.enqueue(sample)

        if !videoOn {
            videoOn = true
            poster.isHidden = true
            display.isHidden = false
        }
        setNeedsLayout()
    }

    private func store(sps: [UInt8], pps: [UInt8]) {
        self.sps = sps
        self.pps = pps
        format = Self.formatDescription(sps: sps, pps: pps)
        awaitingKeyframe = format == nil
    }

    private func resetDecoder() {
        format = nil
        sps = []
        pps = []
        awaitingKeyframe = true
        // The renderer's own flush: the layer's `flush()` went the way of `enqueue(_:)` in the same release.
        display.sampleBufferRenderer.flush()
    }

    /// The layer gave up (a broken NALU, or the system took the decoder back): clear it and ask for her next
    /// keyframe, or the screen would stay on the last image forever.
    private func recover() {
        display.flushAndRemoveImage()
        awaitingKeyframe = true
        askForKeyframe(force: true)
    }

    private func askForKeyframe(force: Bool = false) {
        let now = Date()
        guard force || now.timeIntervalSince(askedForKeyframe) > 1 else { return }
        askedForKeyframe = now
        session?.requestKeyframe()
    }

    // MARK: Geometry

    private var contentSize: CGSize { session?.contentSize ?? RcdpGeometry.defaultSize(phone: phone) }

    private var pictureRect: CGRect {
        RcdpGeometry.zoomed(rect: RcdpGeometry.fitted(content: contentSize, in: bounds), scale: zoomScale, offset: zoomShift)
    }

    /// Where a point of this view lands on her screen, or nil when it misses the picture.
    private func content(_ point: CGPoint) -> CGPoint? {
        RcdpGeometry.normalized(point: point, content: contentSize, in: bounds, scale: zoomScale, offset: zoomShift)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        display.frame = pictureRect
        poster.frame = bounds
        keys.frame = CGRect(x: 0, y: 0, width: 1, height: 1)
    }

    /// Zoom and pan, clamped so the picture never uncovers the black behind it. The screen is only told when
    /// the number actually moved: her chrome would otherwise be asked to change state during its own update.
    private func applyZoom(_ scale: CGFloat, shift: CGSize) {
        let was = (zoomScale, zoomShift)
        let fitted = RcdpGeometry.fitted(content: contentSize, in: bounds)
        zoomScale = min(max(scale, 1), Self.maxZoom)
        if zoomScale <= Self.fittedLimit {
            zoomScale = 1
            zoomShift = .zero
        } else {
            let slack = CGSize(width: fitted.width * (zoomScale - 1) / 2, height: fitted.height * (zoomScale - 1) / 2)
            zoomShift = CGSize(width: min(max(shift.width, -slack.width), slack.width),
                               height: min(max(shift.height, -slack.height), slack.height))
        }
        guard zoomScale != was.0 || zoomShift != was.1 else { return }
        setNeedsLayout()
        layoutIfNeeded()
        onZoom?(zoomScale)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        haptics.prepare()
    }

    // MARK: Gestures

    private func addGestures() {
        let double = UITapGestureRecognizer(target: self, action: #selector(doubleTapped(_:)))
        double.numberOfTapsRequired = 2
        double.delegate = self

        let single = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        single.numberOfTapsRequired = 1
        single.require(toFail: double)

        let pair = UITapGestureRecognizer(target: self, action: #selector(rightTapped(_:)))
        pair.numberOfTouchesRequired = 2
        pair.require(toFail: double)

        let hold = UILongPressGestureRecognizer(target: self, action: #selector(held(_:)))
        hold.minimumPressDuration = 0.5
        hold.delegate = self

        drag.addTarget(self, action: #selector(dragged(_:)))
        drag.maximumNumberOfTouches = 2
        drag.delegate = self

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(pinched(_:)))
        pinch.delegate = self

        finger.addTarget(self, action: #selector(fingered(_:)))
        finger.delegate = self

        desktopGestures = [double, single, pair, hold]
        for gesture in desktopGestures + [finger, drag, pinch] {
            // A touch is passed on when it happens, not once every other gesture has given up on it.
            gesture.delaysTouchesEnded = false
            addGestureRecognizer(gesture)
        }
        applyTouchStyle()
    }

    /// Her phone takes the finger itself; her desktop has a pointer with buttons.
    private func applyTouchStyle() {
        for gesture in desktopGestures { gesture.isEnabled = !phone }
        finger.isEnabled = phone
        drag.minimumNumberOfTouches = phone ? 2 : 1
    }

    /// One finger on her phone, passed on as it moves.
    @objc private func fingered(_ gesture: RemoteFingerGesture) {
        let here = gesture.location(in: self)
        switch gesture.state {
        case .began:
            guard let point = content(here) else { return }
            dragging = true
            dragPoint = point
            lastMove = Date()
            ripple(at: here)
            session?.pointer(.down, button: .left, at: point)
        case .changed:
            draggedTo(here)
        case .ended, .cancelled, .failed:
            liftFinger(at: here, cancelled: gesture.state != .ended)
        default:
            break
        }
    }

    private func liftFinger(at here: CGPoint, cancelled: Bool) {
        guard dragging else { return }
        dragging = false
        let point = content(here) ?? dragPoint ?? CGPoint(x: 0.5, y: 0.5)
        dragPoint = nil
        if cancelled, phone {
            // Her screen has no word for a touch that was called off, and a finger lifted where it landed is a
            // tap: the first finger of a pinch slides aside before it goes.
            session?.pointer(.move, button: .left, at: CGPoint(x: point.x, y: point.y < 0.5 ? point.y + 0.03 : point.y - 0.03))
        }
        session?.pointer(cancelled ? .cancel : .up, button: .left, at: point)
    }

    /// One finger: a left click, with the ripple to show where it went.
    @objc private func tapped(_ gesture: UITapGestureRecognizer) {
        let here = gesture.location(in: self)
        guard let point = content(here) else { return }
        click(.left, at: here, point: point)
    }

    /// A double tap is two clicks, close together: her apps do the selecting, not us.
    @objc private func doubleTapped(_ gesture: UITapGestureRecognizer) {
        let here = gesture.location(in: self)
        guard let point = content(here) else { return }
        click(.left, at: here, point: point)
        click(.left, at: here, point: point)
    }

    /// Two fingers tapping, or one held for half a second: the right button, with a haptic.
    @objc private func rightTapped(_ gesture: UITapGestureRecognizer) {
        rightClick(at: gesture.location(in: self))
    }

    @objc private func held(_ gesture: UILongPressGestureRecognizer) {
        guard gesture.state == .began, !dragging else { return }
        rightClick(at: gesture.location(in: self))
    }

    private func rightClick(at here: CGPoint) {
        guard let point = content(here) else { return }
        if acceptsClicks { haptics.impactOccurred(intensity: 0.8) }
        click(.right, at: here, point: point)
    }

    private func click(_ button: RcdpPointerButton, at here: CGPoint, point: CGPoint) {
        if acceptsClicks { ripple(at: here) }
        session?.pointer(.down, button: button, at: point)
        session?.pointer(.up, button: button, at: point)
    }

    private var acceptsClicks: Bool { session?.acceptsInput == true }

    /// One finger drags her pointer: down, moves at about 60 Hz, up. Two fingers scroll the page she has open,
    /// or pan the picture once it is zoomed.
    @objc private func dragged(_ gesture: UIPanGestureRecognizer) {
        let here = gesture.location(in: self)
        switch gesture.state {
        case .began:
            twoFingers = gesture.numberOfTouches >= 2
            lastTranslation = .zero
            guard !twoFingers, let point = content(here) else { return }
            dragging = true
            dragPoint = point
            lastMove = Date()
            session?.pointer(.down, button: .left, at: point)
        case .changed:
            if twoFingers { trackpad(gesture, at: here) } else { draggedTo(here) }
        case .ended, .cancelled, .failed:
            if twoFingers {
                twoFingers = false
            } else {
                liftFinger(at: here, cancelled: gesture.state != .ended)
            }
        default:
            break
        }
    }

    private func draggedTo(_ here: CGPoint) {
        guard dragging, let point = content(here) else { return }
        let now = Date()
        guard now.timeIntervalSince(lastMove) >= Self.moveInterval else { return }
        lastMove = now
        dragPoint = point
        session?.pointer(.move, button: .left, at: point)
    }

    private func trackpad(_ gesture: UIPanGestureRecognizer, at here: CGPoint) {
        let moved = gesture.translation(in: self)
        let delta = CGSize(width: moved.x - lastTranslation.x, height: moved.y - lastTranslation.y)
        lastTranslation = moved
        guard zoomScale > Self.fittedLimit else {
            guard let point = content(here) else { return }
            // Natural scrolling: fingers down the glass is the wheel up her screen.
            session?.scroll(at: point, dx: -delta.width, dy: -delta.height)
            return
        }
        applyZoom(zoomScale, shift: CGSize(width: zoomShift.width + delta.width, height: zoomShift.height + delta.height))
    }

    /// Pinch zooms around the middle of the picture: the point between two thumbs is not on her desktop.
    @objc private func pinched(_ gesture: UIPinchGestureRecognizer) {
        switch gesture.state {
        case .began:
            pinchFrom = zoomScale
        case .changed:
            applyZoom(pinchFrom * gesture.scale, shift: zoomShift)
        default:
            break
        }
    }

    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        // Holding still mid-drag is a drag, not a right click.
        if gestureRecognizer is UILongPressGestureRecognizer { return !dragging }
        // While she is only being watched, a finger on the picture scrolls the page around it.
        if gestureRecognizer === finger { return acceptsClicks }
        return true
    }

    /// A pinch has to keep working while the fingers are also dragging, or zooming feels broken.
    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer,
                           shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        let pair = [gestureRecognizer, other]
        if pair.contains(where: { $0 is UIPinchGestureRecognizer }) { return true }
        // The second finger has to be seen by the two-finger drag while the first one is still on her phone.
        return pair.contains { $0 === finger } && pair.contains { $0 === drag }
    }

    // MARK: Keyboard

    /// First responder only when the owner asked for it.
    private func applyKeyboard() {
        if keyboardOpen {
            if !keys.isFirstResponder { keys.becomeFirstResponder() }
        } else {
            if keys.isFirstResponder { keys.resignFirstResponder() }
            // A modifier left latched with the keyboard gone would silently change every key after it.
            keys.releaseLatches()
        }
    }

    private func run(_ command: RemoteKeyCommand) {
        guard let session else { return }
        switch command {
        case .paste:
            Task { await session.pushClipboard() }
        case .copy:
            Task { await session.pullClipboard() }
        case .done:
            onKeyboardChanged?(false)
        case let .nav(kind):
            session.nav(kind)
        }
    }

    // MARK: Feedback

    /// The click she should see: a dot that swells and fades under the finger.
    private func ripple(at here: CGPoint) {
        let dot = UIView(frame: CGRect(x: 0, y: 0, width: 44, height: 44))
        dot.center = here
        dot.backgroundColor = .white
        dot.alpha = 0.5
        dot.layer.cornerRadius = 22
        dot.isUserInteractionEnabled = false
        dot.transform = CGAffineTransform(scaleX: 0.4, y: 0.4)
        addSubview(dot)
        UIView.animate(withDuration: 0.28, delay: 0, options: [.curveEaseOut]) {
            dot.alpha = 0
            dot.transform = CGAffineTransform(scaleX: 1.2, y: 1.2)
        } completion: { _ in
            dot.removeFromSuperview()
        }
    }

    // MARK: Decoding

    /// SPS and PPS without start codes, 4-byte length headers: what the format description wants, and what
    /// every NALU is prefixed with once the stream is AVCC.
    static func formatDescription(sps: [UInt8], pps: [UInt8]) -> CMFormatDescription? {
        guard !sps.isEmpty, !pps.isEmpty else { return nil }
        var description: CMFormatDescription?
        sps.withUnsafeBufferPointer { spsRaw in
            pps.withUnsafeBufferPointer { ppsRaw in
                guard let spsStart = spsRaw.baseAddress, let ppsStart = ppsRaw.baseAddress else { return }
                // The call reads a C array of pointers to the two sets, not the bytes themselves.
                let sets = [spsStart, ppsStart]
                let sizes = [sps.count, pps.count]
                let status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: sets,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &description)
                if status != noErr { description = nil }
            }
        }
        return description
    }

    /// One access unit in a block buffer, stamped to be shown as it lands. CoreMedia owns the memory the moment
    /// it takes the buffer, so it is freed here only when it does not.
    static func sample(avcc: [UInt8], format: CMFormatDescription, at time: CMTime) -> CMSampleBuffer? {
        guard avcc.count > 4 else { return nil }
        guard let memory = malloc(avcc.count) else { return nil }
        avcc.withUnsafeBytes { raw in
            if let start = raw.baseAddress { memory.copyMemory(from: start, byteCount: avcc.count) }
        }
        var block: CMBlockBuffer?
        let blockStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: memory, blockLength: avcc.count,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0,
            dataLength: avcc.count, flags: 0, blockBufferOut: &block)
        guard blockStatus == kCMBlockBufferNoErr, let block else {
            free(memory)
            return nil
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: time, decodeTimeStamp: .invalid)
        var sampleSize = avcc.count
        var sample: CMSampleBuffer?
        let status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format, sampleCount: 1,
            sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize, sampleBufferOut: &sample)
        guard status == noErr, let sample else { return nil }
        showAtOnce(sample)
        return sample
    }

    /// The layer is given no timebase and is never told to play: this attachment is what puts a sample on the
    /// screen the moment it arrives, so a stall leaves no queue of frames to catch up on.
    private static func showAtOnce(_ sample: CMSampleBuffer) {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary],
              let flags = attachments.first else { return }
        flags[kCMSampleAttachmentKey_DisplayImmediately as NSString] = true
    }
}

// MARK: - SwiftUI

/// Her live screen. What the chrome around it needs (the zoom for the reset chip, the keyboard flag when the
/// bar's Done is tapped) comes back as a callback; nothing else of the stream is the screen's business.
/// Main actor because every part of it is: the session, the representable's own methods and the coordinator all
/// live where UIKit does.
@MainActor
struct H264RemoteView: UIViewRepresentable {
    let session: RcdpSession
    var phone: Bool
    var keyboardOpen: Bool
    /// Bumped to fit the picture again.
    var zoomReset: Int
    var onZoom: @MainActor (CGFloat) -> Void
    var onKeyboardChanged: @MainActor (Bool) -> Void

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> RemoteScreenView {
        let view = RemoteScreenView(frame: .zero)
        view.attach(session)
        return view
    }

    func updateUIView(_ view: RemoteScreenView, context: Context) {
        view.attach(session)
        view.phone = phone
        view.keyboardOpen = keyboardOpen
        view.onZoom = onZoom
        view.onKeyboardChanged = onKeyboardChanged
        if context.coordinator.zoomReset != zoomReset {
            context.coordinator.zoomReset = zoomReset
            view.resetZoom()
        }
    }

    static func dismantleUIView(_ view: RemoteScreenView, coordinator: Coordinator) {
        view.detach()
    }

    @MainActor
    final class Coordinator {
        var zoomReset = -1
    }
}
