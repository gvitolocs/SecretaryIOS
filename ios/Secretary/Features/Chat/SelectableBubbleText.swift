import SwiftUI
import UIKit

// MARK: - A bubble's words, selectable after a double tap (LA-C120, fixes IOSCH-01)

/// The words of one chat bubble: the plain `Text` they have always been, and after a double tap on them the
/// same words in a real text view, so the system's selection handles, the drag across the whole message and
/// the Copy / Look Up / Share menu come up.
///
/// Swapping on the double tap is what keeps everything else as it was: single taps (links, buttons), the
/// long-press menu, the swipe to reply and the scroll all behave exactly as before, because nothing but the
/// tap gesture is in the view tree until the double tap happens. The text view leaves again once the
/// selection is over, and only one bubble is ever in it - the id is the chat's state (`ChatActions`).
struct ChatBubbleText: View {
    let item: TimelineItem
    let isUser: Bool
    /// The chat view's action state. Nil where a bubble is not the live transcript's (AllChatsView's
    /// read-only copy of a conversation): no double tap there, so no selection either.
    let actions: ChatActions?
    /// Where the double tap landed, so the text view can select the word under the finger.
    @State private var tapPoint: CGPoint?

    private var source: AttributedString {
        isUser ? LinkText.attributed(item.displayText) : ChatMarkdown.inline(item.displayText)
    }

    /// This bubble holds the chat's one text-selection id.
    private var selectingText: Bool { actions?.selectingTextId == item.id }

    /// Offered in the live chat only, never while messages are being multi-selected (the tap there is the
    /// checkmark's) and never on the bubble that is already a text view (its double taps are UIKit's own).
    private var offered: Bool {
        guard let actions, !actions.selecting else { return false }
        return !selectingText
    }

    var body: some View {
        bubble
            // Simultaneous, so a single tap is not held back beyond the system's own double-tap wait and the
            // row's swipe and long press keep their touches.
            .simultaneousGesture(SpatialTapGesture(count: 2).onEnded { tap in
                tapPoint = tap.location
                actions?.selectText(in: item.id)
            }, including: offered ? .all : .none)
    }

    @ViewBuilder private var bubble: some View {
        if selectingText {
            SelectableBubbleText(source: source, textColor: textColor, linkColor: linkColor, tapPoint: tapPoint,
                                 onEnd: { actions?.endTextSelection(on: item.id) })
        } else {
            Text(source)
        }
    }

    /// What `foregroundStyle(isUser ? Color.white : Color.primary)` shows (`Theme.text` is `UIColor.label`).
    private var textColor: UIColor { isUser ? .white : .label }

    /// The link colour the `Text` gets from its `.tint`: white on the owner's bubble, the accent on hers.
    private var linkColor: UIColor { isUser ? .white : UIColor(named: "AccentColor") ?? .link }
}

/// The bubble's words as a `UITextView`: not editable, selectable, not scrolling, no insets, sized the way
/// the `Text` it replaced was. After layout it becomes first responder, selects the word the double tap
/// landed on and leaves the system's menu up; the owner then drags the handles over as much of the message
/// as he wants, because it is one text view.
///
/// It ends - the bubble becomes a `Text` again - when the selection becomes empty, when it loses the first
/// responder (the composer's keyboard takes it) or when the chat is tapped anywhere else.
struct SelectableBubbleText: UIViewRepresentable {
    let source: AttributedString
    let textColor: UIColor
    let linkColor: UIColor
    let tapPoint: CGPoint?
    let onEnd: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        // The Text here carried the default body font; it follows Dynamic Type as SwiftUI's does.
        view.font = .preferredFont(forTextStyle: .body)
        view.adjustsFontForContentSizeCategory = true
        view.delegate = context.coordinator
        view.accessibilityIdentifier = "selectableBubbleText"
        context.coordinator.sync(view)
        // A selection is otherwise a drag source: long-pressing a word would start dragging it out instead
        // of leaving the row alone. This bubble only has to hand over text.
        if let drag = view.textDragInteraction { view.removeInteraction(drag) }
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {
        context.coordinator.parent = self
        context.coordinator.sync(view)
        context.coordinator.selectWord(in: view)
    }

    static func dismantleUIView(_ view: UITextView, coordinator: Coordinator) {
        coordinator.stop()
    }

    /// The size the `Text` had: the words laid out in the width offered, and no wider than that (a short
    /// message keeps a narrow bubble). Measured the way `ComposerTextView` measures.
    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UITextView, context: Context) -> CGSize? {
        guard let width = proposal.width, width > 1, width < CGFloat.greatestFiniteMagnitude else { return nil }
        let fitting = uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude))
        return CGSize(width: min(ceil(fitting.width), ceil(width)), height: ceil(fitting.height))
    }

    @MainActor final class Coordinator: NSObject, UITextViewDelegate, UIGestureRecognizerDelegate {
        var parent: SelectableBubbleText
        init(_ parent: SelectableBubbleText) { self.parent = parent }

        private weak var view: UITextView?
        private var applied: AttributedString?
        /// The word under the tap has been selected once, and the first responder has been taken.
        private var activated = false
        /// Suppresses the empty-selection callback the activation itself causes.
        private var activating = false
        /// A tap outside the text view ends the selection. It lives on the window, which owns it.
        private var tapAway: UITapGestureRecognizer?
        private weak var tapHost: UIView?

        /// The words, in the UIKit scope the text view reads. New text (a message that changed under the
        /// selection) starts the whole thing over, so the word under the finger is selected again.
        func sync(_ view: UITextView) {
            self.view = view
            guard applied != parent.source else { return }
            applied = parent.source
            activated = false
            let base = view.font ?? .preferredFont(forTextStyle: .body)
            view.attributedText = BubbleTextUI.attributed(from: parent.source, base: base, color: parent.textColor)
            view.linkTextAttributes = [.foregroundColor: parent.linkColor]
        }

        /// First responder, the word under the tap selected, the menu up - after the swap laid the view out,
        /// since neither the point nor the text geometry exists before it.
        func selectWord(in view: UITextView) {
            guard !activated else { return }
            activated = true
            activating = true
            DispatchQueue.main.async { [weak self, weak view] in
                guard let self, let view else { return }
                view.becomeFirstResponder()
                if let point = self.parent.tapPoint, let position = view.closestPosition(to: point),
                   let word = view.tokenizer.rangeEnclosingPosition(position, with: .word, inDirection: .storage(.forward)),
                   !word.isEmpty {
                    view.selectedTextRange = word
                }
                self.watchTaps(in: view)
                self.activating = false
                // Nothing under the tap (whitespace, a finished layout that never landed): back to the Text
                // rather than a caret with no menu.
                if view.selectedTextRange?.isEmpty ?? true { self.end() }
            }
        }

        /// From `dismantleUIView` only. The recognizer is the window's, so it goes with the text view, and
        /// the first responder is given up rather than left dangling.
        func stop() {
            if let tapAway, let tapHost { tapHost.removeGestureRecognizer(tapAway) }
            tapAway = nil
            tapHost = nil
            if view?.isFirstResponder == true { view?.resignFirstResponder() }
            view = nil
        }

        // MARK: Ending

        /// One runloop late: a double tap that lands on another bubble in the same event wins, because by
        /// then this bubble no longer holds the id, and `endTextSelection` is guarded by it.
        private func end() {
            DispatchQueue.main.async { self.parent.onEnd() }
        }

        /// The window sees every tap, so the text view keeps its own (caret, handles, double-tap a word).
        private func watchTaps(in view: UITextView) {
            guard tapAway == nil, let host = view.window else { return }
            let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
            tap.cancelsTouchesInView = false
            tap.delaysTouchesBegan = false
            tap.delaysTouchesEnded = false
            tap.delegate = self
            host.addGestureRecognizer(tap)
            tapAway = tap
            tapHost = host
        }

        @objc private func tapped(_ tap: UITapGestureRecognizer) {
            guard let host = tapHost, let view,
                  let hit = host.hitTest(tap.location(in: host), with: nil) else { return }
            if hit == view || hit.isDescendant(of: view) { return }
            end()
        }

        func textViewDidChangeSelection(_ textView: UITextView) {
            guard !activating, textView.selectedTextRange?.isEmpty ?? true else { return }
            end()
        }

        func textViewDidEndEditing(_ textView: UITextView) {
            end()
        }

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer,
                               shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
    }
}

/// A chat bubble's `AttributedString` is written in the SwiftUI scope - markdown's `inlinePresentationIntent`,
/// a `link`, and the colour and font `Text` takes from its modifiers - and a `UITextView` reads none of them.
/// This is the same words, with the same look, in the UIKit scope.
enum BubbleTextUI {
    /// `source` for UIKit: `base` and `color` throughout, bold and italic from the emphasis markdown asked
    /// for, a monospaced face for code, every link kept as a link.
    static func attributed(from source: AttributedString, base: UIFont, color: UIColor) -> NSAttributedString {
        let result = NSMutableAttributedString(string: String(source.characters),
                                               attributes: [.font: base, .foregroundColor: color])
        let length = result.length
        for run in source.runs {
            guard let range = NSRange(run.range, in: source), range.upperBound <= length else { continue }
            var attributes: [NSAttributedString.Key: Any] = [.foregroundColor: color]
            let intent: AttributedStringInlinePresentationIntent? = run.inlinePresentationIntent
            let plain = base.fontDescriptor.symbolicTraits
            var traits = plain
            var font = base
            if let intent {
                if intent.contains(.stronglyEmphasized) { traits.insert(.traitBold) }
                if intent.contains(.emphasized) { traits.insert(.traitItalic) }
                // SwiftUI renders code spans in the same size, monospaced.
                if intent.contains(.code) { font = .monospacedSystemFont(ofSize: base.pointSize, weight: .regular) }
            }
            if traits != plain, let descriptor = font.fontDescriptor.withSymbolicTraits(traits) {
                font = UIFont(descriptor: descriptor, size: base.pointSize)
            }
            attributes[.font] = font
            if let url: URL = run.link { attributes[.link] = url }
            result.addAttributes(attributes, range: range)
        }
        return result
    }
}
