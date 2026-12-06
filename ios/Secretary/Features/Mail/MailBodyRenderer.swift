import SwiftUI
import UIKit
import WebKit

// How a letter reaches the screen. LuciMail sends plain text, HTML, or text that the server has
// stripped out of HTML — and a strip leaves the mess behind: `&amp;`, the invisible padding of a
// preheader, whole CSS rules, tracking links a mile long. Everything that decides what mail looks
// like lives here, so it can be tested without a mailbox.

// MARK: - Sender and date

enum MailFormatting {
    /// `"Display Name <addr@example.com>"` split into what to show and the address under it.
    struct Sender: Equatable, Sendable {
        var display: String
        var address: String
    }

    static func sender(from raw: String) -> Sender {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let open = text.firstIndex(of: "<"),
              let close = text[open...].firstIndex(of: ">"),
              close != open
        else {
            return Sender(display: text, address: text)
        }
        let address = text[text.index(after: open)..<close].trimmingCharacters(in: .whitespaces)
        var name = text[..<open].trimmingCharacters(in: .whitespaces)
        // `"Vitolo, Giuseppe" <a@b.c>`: the quotes are addressing syntax, not part of the name.
        for quote in ["\"", "'"] where name.hasPrefix(quote) && name.hasSuffix(quote) && name.count > 2 {
            name = String(name.dropFirst().dropLast()).trimmingCharacters(in: .whitespaces)
        }
        if name.isEmpty { return Sender(display: address, address: address) }
        if address.isEmpty { return Sender(display: name, address: name) }
        return Sender(display: name, address: address)
    }

    /// Short form for a list row: the time today, the day this year, the year before that.
    static func conciseDate(from raw: String) -> String {
        let fallback = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsed = parseDate(raw) else { return fallback }
        let calendar = Calendar.current
        if calendar.isDateInToday(parsed.date) {
            return parsed.hasTime ? english("HH:mm", parsed.date) : english("MMM d", parsed.date)
        }
        return calendar.isDate(parsed.date, equalTo: Date(), toGranularity: .year)
            ? english("MMM d", parsed.date)
            : english("MMM d, yyyy", parsed.date)
    }

    /// The whole stamp, for the message screen.
    static func fullDate(from raw: String) -> String {
        let fallback = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsed = parseDate(raw) else { return fallback }
        return parsed.hasTime
            ? english("MMM d, yyyy 'at' HH:mm", parsed.date)
            : english("MMM d, yyyy", parsed.date)
    }

    private struct ParsedDate {
        var date: Date
        var hasTime: Bool
    }

    private static func parseDate(_ raw: String) -> ParsedDate? {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        // RFC-2822 allows a comment after the zone: "… +0100 (CET)".
        if let paren = text.firstIndex(of: "(") {
            text = String(text[..<paren]).trimmingCharacters(in: .whitespaces)
        }
        if let parsed = parseDateText(text) { return parsed }
        // A weekday Lucina's server did not write in English ("Ven, 6 dic 2026 …"): drop it and try again.
        if let comma = text.firstIndex(of: ",") {
            let rest = String(text[text.index(after: comma)...]).trimmingCharacters(in: .whitespaces)
            return parseDateText(rest)
        }
        return nil
    }

    private static func parseDateText(_ text: String) -> ParsedDate? {
        guard !text.isEmpty else { return nil }
        let iso = ISO8601DateFormatter()
        let optionSets: [ISO8601DateFormatter.Options] = [
            [.withInternetDateTime, .withFractionalSeconds],
            [.withInternetDateTime],
        ]
        for options in optionSets {
            iso.formatOptions = options
            if let date = iso.date(from: text) {
                return ParsedDate(date: date, hasTime: text.count > 10)
            }
        }
        iso.formatOptions = [.withFullDate]
        if let date = iso.date(from: text) { return ParsedDate(date: date, hasTime: false) }
        let formats: [(String, Bool)] = [
            ("EEE, d MMM yyyy HH:mm:ss Z", true),
            ("EEE, d MMM yyyy HH:mm:ss zzz", true),
            ("EEE, d MMM yyyy HH:mm:ss", true),
            ("EEE, d MMM yyyy HH:mm Z", true),
            ("EEE, d MMM yyyy HH:mm zzz", true),
            ("d MMM yyyy HH:mm:ss Z", true),
            ("d MMM yyyy HH:mm Z", true),
            ("yyyy-MM-dd HH:mm:ss Z", true),
            ("yyyy-MM-dd HH:mm:ssXXXXX", true),
            ("yyyy-MM-dd'T'HH:mm:ssXXXXX", true),
            ("yyyy-MM-dd'T'HH:mm:ss", true),
            ("yyyy-MM-dd'T'HH:mm", true),
            ("yyyy-MM-dd HH:mm:ss", true),
            ("yyyy-MM-dd HH:mm", true),
            ("EEE, d MMM yyyy", false),
            ("d MMM yyyy", false),
            ("MMM d, yyyy", false),
            ("yyyy-MM-dd", false),
        ]
        for (format, hasTime) in formats {
            if let date = englishFormatter(format).date(from: text) {
                return ParsedDate(date: date, hasTime: hasTime)
            }
        }
        return nil
    }

    /// Dates are always formatted in English: a mail header is not the app's own text.
    private static func englishFormatter(_ format: String) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.calendar = Calendar(identifier: .gregorian)
        formatter.timeZone = .current
        formatter.dateFormat = format
        return formatter
    }

    private static func english(_ format: String, _ date: Date) -> String {
        englishFormatter(format).string(from: date)
    }
}

// MARK: - Body

enum MailBodyRenderer {
    /// Tags that only appear in HTML. A plain letter has no business carrying them.
    static let htmlMarkers = ["<!doctype", "<html", "<body", "<table", "<div", "<p>", "<p ", "<br", "<style", "<img"]

    static func looksLikeHTML(_ text: String) -> Bool {
        let lower = text.lowercased()
        return htmlMarkers.contains { lower.contains($0) }
    }

    /// Whether the web view takes over: a real HTML part wins, otherwise a text part that is HTML anyway.
    static func isHTML(html: String?, text: String?) -> Bool {
        if let html, !html.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return true }
        return looksLikeHTML(text ?? "")
    }

    // MARK: Plain text

    /// Entities decoded, invisible padding gone, leaked CSS out, blank lines under control.
    static func clean(_ text: String) -> String {
        var out = text
        out = replacingEntities(in: out)
        out = removingInvisible(in: out)
        out = strippingCSS(in: out)
        return tidyLines(out)
    }

    /// The body as readable, tappable text.
    static func attributed(_ text: String) -> AttributedString {
        let cleaned = clean(text)
        let links = linkRanges(in: cleaned)
        var out = AttributedString()
        var cursor = cleaned.startIndex
        for (range, url) in links {
            guard range.lowerBound >= cursor, range.upperBound <= cleaned.endIndex else { continue }
            out.append(AttributedString(cleaned[cursor..<range.lowerBound]))
            var link = AttributedString(linkLabel(for: url))
            link.link = URL(string: url)
            out.append(link)
            cursor = range.upperBound
        }
        out.append(AttributedString(cleaned[cursor...]))
        return out
    }

    /// A long URL is unreadable in a paragraph: show host and a hint of the path, keep the target whole.
    static func linkLabel(for url: String) -> String {
        var label = url
        for scheme in ["https://", "http://", "ftp://", "mailto:"] {
            if label.lowercased().hasPrefix(scheme) {
                label = String(label.dropFirst(scheme.count))
                break
            }
        }
        if label.lowercased().hasPrefix("www.") { label = String(label.dropFirst(4)) }
        guard label.count > 60 else { return label.isEmpty ? url : label }
        guard let slash = label.firstIndex(of: "/") else { return label + "…" }
        return String(label[..<slash]) + "/…"
    }

    private static let namedEntities: [String: String] = [
        "amp": "&", "lt": "<", "gt": ">", "quot": "\"", "apos": "'",
        "nbsp": "\u{00A0}", "zwnj": "\u{200C}", "zwj": "\u{200D}", "shy": "\u{00AD}",
        "mdash": "—", "ndash": "–", "hellip": "…", "bull": "•", "middot": "·",
        "lsquo": "\u{2018}", "rsquo": "\u{2019}", "ldquo": "\u{201C}", "rdquo": "\u{201D}",
        "deg": "°", "copy": "©", "reg": "®", "trade": "™", "sect": "§", "para": "¶",
        "euro": "€", "pound": "£", "yen": "¥", "cent": "¢", "micro": "µ",
        "plusmn": "±", "times": "×", "divide": "÷", "laquo": "«", "raquo": "»",
        "frac12": "½", "frac14": "¼", "frac34": "¾", "minus": "−",
        "larr": "←", "uarr": "↑", "rarr": "→", "harr": "↔",
        "spades": "♠", "clubs": "♣", "hearts": "♥", "diams": "♦",
    ]

    private static func replacingEntities(in text: String) -> String {
        var out = ""
        out.reserveCapacity(text.count)
        var rest = Substring(text)
        while let amp = rest.firstIndex(of: "&") {
            out += rest[..<amp]
            let after = rest.index(after: amp)
            guard let semicolon = rest[after...].firstIndex(of: ";"),
                  rest.distance(from: after, to: semicolon) <= 12
            else {
                out += "&"
                rest = rest[after...]
                continue
            }
            let name = String(rest[after..<semicolon])
            if let replacement = entityReplacement(for: name) {
                out += replacement
            } else {
                // Not an entity we know: leave it exactly as it came.
                out += "&" + name + ";"
            }
            rest = rest[rest.index(after: semicolon)...]
        }
        out += rest
        return out
    }

    private static func entityReplacement(for name: String) -> String? {
        if let named = namedEntities[name] ?? namedEntities[name.lowercased()] { return named }
        guard name.hasPrefix("#") else { return nil }
        let digits = name.dropFirst()
        let value: UInt32?
        if digits.lowercased().hasPrefix("x") {
            value = UInt32(digits.dropFirst(), radix: 16)
        } else {
            value = UInt32(digits)
        }
        guard let value else { return nil }
        // `String(decoding:)` substitutes U+FFFD for anything that is not a scalar (a surrogate pair,
        // a value past 0x10FFFF) instead of trapping, so the result is checked before it is taken.
        guard value > 0, value <= 0x10FFFF else { return nil }
        let decoded = String(decoding: [value], as: UTF32.self)
        guard decoded.unicodeScalars.count == 1, !decoded.unicodeScalars.contains("\u{FFFD}") else { return nil }
        return decoded
    }

    /// Zero-width and invisible characters: the padding a campaign hides in the preheader.
    static func removingInvisible(in text: String) -> String {
        let invisible: Set<Character> = ["\u{200B}", "\u{200C}", "\u{200D}", "\u{034F}", "\u{FEFF}", "\u{2060}", "\u{00AD}"]
        return String(text.filter { !invisible.contains($0) })
            .replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    private static let cssProperties: Set<String> = [
        "background", "background-color", "background-image", "background-position", "background-repeat",
        "border", "border-bottom", "border-collapse", "border-color", "border-left", "border-radius",
        "border-right", "border-spacing", "border-top", "border-width", "box-shadow", "box-sizing",
        "clear", "color", "cursor", "direction", "display", "float", "font", "font-family", "font-size",
        "font-style", "font-weight", "height", "letter-spacing", "line-height", "list-style",
        "list-style-type", "margin", "margin-bottom", "margin-left", "margin-right", "margin-top",
        "max-height", "max-width", "min-height", "min-width", "opacity", "outline", "overflow",
        "padding", "padding-bottom", "padding-left", "padding-right", "padding-top", "page-break-inside",
        "pointer-events", "position", "resize", "speak", "table-layout", "text-align", "text-decoration",
        "text-indent", "text-shadow", "text-transform", "vertical-align", "visibility", "white-space",
        "width", "word-break", "word-spacing", "z-index",
    ]

    /// CSS that came along when the tags were stripped: `@media` blocks and `selector { … }` rules.
    static func strippingCSS(in text: String) -> String {
        var out = text
            .replacingOccurrences(of: #"(?m)^[ \t]*@(?:import|charset)\b[^;\n]*;?[ \t]*\n?"#, with: "", options: .regularExpression)
        while let range = cssBlockRange(in: out) {
            out.removeSubrange(range)
        }
        return out
    }

    private static func cssBlockRange(in text: String) -> Range<String.Index>? {
        var searchFrom = text.startIndex
        while let brace = text[searchFrom...].firstIndex(of: "{") {
            if let close = matchingCloseBrace(in: text, open: brace) {
                let (selectorRange, selectorStart) = selectorBounds(in: text, brace: brace)
                let selector = String(text[selectorStart..<brace]).trimmingCharacters(in: .whitespacesAndNewlines)
                let body = String(text[text.index(after: brace)..<close])
                if selector.hasPrefix("@") || (looksLikeSelector(selector) && looksLikeDeclarations(body)) {
                    var end = text.index(after: close)
                    if end < text.endIndex, text[end] == "\r" { end = text.index(after: end) }
                    if end < text.endIndex, text[end] == "\n" { end = text.index(after: end) }
                    return selectorRange.lowerBound..<end
                }
            }
            searchFrom = text.index(after: brace)
        }
        return nil
    }

    /// Where the rule starts: back over the selector and the spaces in front of it, to the line's edge.
    private static func selectorBounds(in text: String, brace: String.Index) -> (Range<String.Index>, String.Index) {
        var contentStart = brace
        while contentStart > text.startIndex {
            let previous = text.index(before: contentStart)
            let character = text[previous]
            if character == "\n" || character == "}" || character == "{" { break }
            contentStart = previous
        }
        var start = contentStart
        while start > text.startIndex {
            let previous = text.index(before: start)
            if text[previous] != " ", text[previous] != "\t" { break }
            start = previous
        }
        return (start..<brace, contentStart)
    }

    private static func matchingCloseBrace(in text: String, open: String.Index) -> String.Index? {
        var index = text.index(after: open)
        var depth = 1
        while index < text.endIndex {
            switch text[index] {
            case "{": depth += 1
            case "}": depth -= 1
            default: break
            }
            if depth == 0 { return index }
            index = text.index(after: index)
        }
        return nil
    }

    private static func looksLikeSelector(_ selector: String) -> Bool {
        let lastLine = selector.components(separatedBy: "\n").last ?? selector
        let trimmed = lastLine.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= 160 else { return false }
        let allowed = CharacterSet(charactersIn:
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 .,:;*_>#[]()\"'-=+/\\%&@~^$?!{}")
        guard trimmed.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return false }
        return trimmed.contains(where: { $0.isLetter || $0.isNumber })
    }

    private static func looksLikeDeclarations(_ body: String) -> Bool {
        var seen = 0
        for line in body.components(separatedBy: "\n") {
            for piece in line.components(separatedBy: ";") {
                let item = piece.trimmingCharacters(in: .whitespacesAndNewlines)
                if item.isEmpty || item.hasPrefix("/*") || item.hasPrefix("*/") { continue }
                guard let colon = item.firstIndex(of: ":") else { return false }
                var name = String(item[..<colon]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                while name.hasPrefix("-") { name.removeFirst() }
                guard cssProperties.contains(name) || name.hasPrefix("mso-") else { return false }
                seen += 1
            }
        }
        return seen > 0
    }

    /// Trailing spaces off every line, and no more than one empty line where three or more piled up.
    static func tidyLines(_ text: String) -> String {
        var out: [String] = []
        var blanks = 0
        for raw in text.components(separatedBy: "\n") {
            let line = raw
                .replacingOccurrences(of: "\r", with: "")
                .replacingOccurrences(of: "[ \\t]+$", with: "", options: .regularExpression)
            if line.isEmpty {
                blanks += 1
                continue
            }
            if blanks > 0 {
                out.append(contentsOf: Array(repeating: "", count: blanks >= 3 ? 1 : blanks))
                blanks = 0
            }
            out.append(line)
        }
        while out.last == "" { out.removeLast() }
        while out.first == "" { out.removeFirst() }
        return out.joined(separator: "\n")
    }

    // MARK: Links

    /// Every URL in the text, wrapped or bare, in reading order and without overlaps.
    private static func linkRanges(in text: String) -> [(Range<String.Index>, String)] {
        // `[https://…], <https://…>, [<https://…>]: the wrapper is noise, the address is the link.
        let wrapped = matches(in: text, pattern: #"[<\[]\s*<?\s*((?:https?|ftp|mailto:)[^<>\[\]\s]+?)\s*>?\s*[>\]]"#)
        let bare = matches(in: text, pattern: #"(?i)((?:https?|ftp)://[^\s<>"'\[\]|\\]+)"#)
            .filter { candidate in !wrapped.contains { $0.0.overlaps(candidate.0) } }
        return (wrapped + bare).sorted { $0.0.lowerBound < $1.0.lowerBound }
    }

    private static func matches(in text: String, pattern: String) -> [(Range<String.Index>, String)] {
        guard let expression = try? NSRegularExpression(pattern: pattern) else { return [] }
        let full = NSRange(text.startIndex..<text.endIndex, in: text)
        var out: [(Range<String.Index>, String)] = []
        for match in expression.matches(in: text, range: full) {
            guard let urlRange = Range(match.range(at: 1), in: text),
                  let wholeRange = Range(match.range, in: text)
            else { continue }
            guard let trimmed = trimmedURL(String(text[urlRange])) else { continue }
            // A wrapped link loses its brackets; a trailing comma or full stop stays where it was.
            let end = trimmed.count == text[urlRange].count
                ? wholeRange.upperBound
                : text.index(urlRange.lowerBound, offsetBy: trimmed.count)
            out.append((wholeRange.lowerBound..<end, trimmed))
        }
        return out
    }

    /// Drops the sentence punctuation a bare URL usually picks up.
    private static func trimmedURL(_ raw: String) -> String? {
        var url = raw
        while let last = url.last, ".,;:!?'\"]>»".contains(last) {
            url.removeLast()
        }
        while url.hasSuffix(")"), url.filter({ $0 == "(" }).count < url.filter({ $0 == ")" }).count {
            url.removeLast()
        }
        while url.hasPrefix("(") { url.removeFirst() }
        return url.isEmpty || URL(string: url) == nil ? nil : url
    }

    // MARK: HTML

    /// The page as it goes to the web view: the mail's own markup, with a viewport and readable defaults.
    static func document(forHTML html: String) -> String {
        let body = html.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = body.lowercased()
        let head = "<meta charset=\"utf-8\">"
            + "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=1.0\">"
            + "<style>" + css + "</style>"
        if lower.contains("<html") || lower.contains("<!doctype") {
            return injectingHead(into: body, head: head)
        }
        return "<!doctype html><html><head>" + head + "</head><body>" + body + "</body></html>"
    }

    private static func injectingHead(into html: String, head: String) -> String {
        let patterns = ["<head[^>]*>", "<html[^>]*>", "<body[^>]*>"]
        for pattern in patterns {
            guard let expression = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { continue }
            let full = NSRange(html.startIndex..<html.endIndex, in: html)
            guard let match = expression.firstMatch(in: html, options: [], range: full),
                  let range = Range(match.range, in: html)
            else { continue }
            // Viewport and defaults go first, so the mail's own rules still win where it says so.
            return html[..<range.upperBound] + head + html[range.upperBound...]
        }
        return head + html
    }

    private static let css = """
    :root { color-scheme: light dark; }
    html, body { margin: 0; padding: 0; }
    body {
      font-family: -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif;
      font-size: 15px; line-height: 1.45;
      padding: 4px 2px 12px;
      background-color: #ffffff; color: #1c1c1e;
      overflow-wrap: break-word; word-break: break-word;
    }
    @media (prefers-color-scheme: dark) {
      body { background-color: #1c1c1e; color: #ececf0; }
      a { color: #68b5ff; }
    }
    a { color: #0a84ff; }
    img, video, iframe, table { max-width: 100%; height: auto; }
    table { border-collapse: collapse; }
    pre { white-space: pre-wrap; overflow-x: auto; }
    blockquote { margin: 0 0 0 12px; padding-left: 12px; border-left: 3px solid rgba(120,120,128,0.36); }
    """
}

// MARK: - The web view

/// An HTML letter, rendered by WebKit in a sandbox: no JavaScript, no storage, and every link
/// leaves for the browser instead of burying the mail under a redirect.
struct MailBodyWebView: UIViewRepresentable {
    var document: String
    /// The height the page needs, so the message scrolls as one piece instead of clipping.
    var onHeight: @MainActor (CGFloat) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(onHeight: onHeight) }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        let preferences = WKWebpagePreferences()
        preferences.allowsContentJavaScript = false
        configuration.defaultWebpagePreferences = preferences
        // Nothing an email loads may outlive this screen.
        configuration.websiteDataStore = .nonPersistent()
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = context.coordinator
        view.allowsBackForwardNavigationGestures = false
        view.isOpaque = false
        view.backgroundColor = .clear
        view.scrollView.isScrollEnabled = false
        view.scrollView.contentInsetAdjustmentBehavior = .never
        context.coordinator.webView = view
        context.coordinator.watchContentSize(of: view)
        view.loadHTMLString(document, baseURL: nil)
        context.coordinator.loaded = document
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {
        context.coordinator.onHeight = onHeight
        guard context.coordinator.loaded != document else { return }
        context.coordinator.loaded = document
        view.loadHTMLString(document, baseURL: nil)
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.navigationDelegate = nil
        view.stopLoading()
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate {
        var onHeight: @MainActor (CGFloat) -> Void
        var loaded: String?
        weak var webView: WKWebView?
        private var contentSizeObservation: NSKeyValueObservation?
        private var reportedHeight: CGFloat = 0

        init(onHeight: @escaping @MainActor (CGFloat) -> Void) {
            self.onHeight = onHeight
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            reportContentSize()
            // Fonts and images land after the page is done, and JavaScript stays off, so the page
            // is measured again instead of asked.
            for delay in [0.4, 1.2] {
                DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self, weak webView] in
                    guard webView != nil else { return }
                    self?.reportContentSize()
                }
            }
        }

        /// Links go to the app that owns them; a mail web view never browses the web.
        func webView(
            _ webView: WKWebView,
            decidePolicyFor action: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let url = action.request.url, let scheme = url.scheme?.lowercased(), scheme != "about" else {
                decisionHandler(.allow)
                return
            }
            let isWeb = scheme == "http" || scheme == "https"
            // The page and the resources it pulls in ask as `.other`; a tap never does.
            if isWeb, action.navigationType == .other {
                decisionHandler(.allow)
                return
            }
            decisionHandler(.cancel)
            if isWeb || scheme == "mailto" || scheme == "tel" || scheme == "sms" || scheme == "geo" {
                UIApplication.shared.open(url)
            }
        }

        func watchContentSize(of webView: WKWebView) {
            contentSizeObservation = webView.scrollView.observe(\.contentSize, options: [.initial, .new]) { [weak self] _, _ in
                Task { @MainActor in self?.reportContentSize() }
            }
        }

        private func reportContentSize() {
            guard let view = webView else { return }
            set(height: ceil(view.scrollView.contentSize.height))
        }

        private func set(height: CGFloat) {
            let next = min(max(height, 24), 24_000)
            guard abs(next - reportedHeight) > 1 else { return }
            reportedHeight = next
            onHeight(next)
        }
    }
}
