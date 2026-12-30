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
            return parsed.hasTime ? formatCached(.timeOnly, parsed.date) : formatCached(.monthDay, parsed.date)
        }
        return calendar.isDate(parsed.date, equalTo: Date(), toGranularity: .year)
            ? formatCached(.monthDay, parsed.date)
            : formatCached(.monthDayYear, parsed.date)
    }

    /// The whole stamp, for the message screen.
    static func fullDate(from raw: String) -> String {
        let fallback = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsed = parseDate(raw) else { return fallback }
        return parsed.hasTime
            ? formatCached(.fullWithTime, parsed.date)
            : formatCached(.monthDayYear, parsed.date)
    }

    /// The instant a stamp means, for putting a list in order. Nil when nothing can be read in it.
    static func date(from raw: String) -> Date? { parseDate(raw)?.date }

    private struct ParsedDate {
        var date: Date
        var hasTime: Bool
    }

    private enum DisplayFormat: CaseIterable {
        case timeOnly, monthDay, monthDayYear, fullWithTime

        var pattern: String {
            switch self {
            case .timeOnly: return "HH:mm"
            case .monthDay: return "MMM d"
            case .monthDayYear: return "MMM d, yyyy"
            case .fullWithTime: return "MMM d, yyyy 'at' HH:mm"
            }
        }
    }

    /// Reusable formatters and a bounded parse cache behind one lock. `DateFormatter` and
    /// `ISO8601DateFormatter` are expensive to construct (~0.5–2 ms each) and not thread-safe;
    /// building them once turns sorting and list rendering from seconds of main-thread stalls
    /// into sub-millisecond lookups.
    private final class FormatterPool: @unchecked Sendable {
        static let shared = FormatterPool()

        private let lock = NSLock()
        private let isoFormatters: [(ISO8601DateFormatter, Bool)]
        private let parseFormatters: [(DateFormatter, Bool)]
        private let displayFormatters: [DisplayFormat: DateFormatter]
        private var parsedCache: [String: ParsedDate?] = [:]
        private static let maxCacheEntries = 2048

        private init() {
            let isoSpecs: [(ISO8601DateFormatter.Options, Bool)] = [
                ([.withInternetDateTime, .withFractionalSeconds], true),
                ([.withInternetDateTime], true),
                ([.withFullDate], false),
            ]
            isoFormatters = isoSpecs.map { options, hasTime in
                let f = ISO8601DateFormatter()
                f.formatOptions = options
                return (f, hasTime)
            }
            let parseSpecs: [(String, Bool)] = [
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
            parseFormatters = parseSpecs.map { pattern, hasTime in
                (Self.makeEnglishFormatter(pattern), hasTime)
            }
            var displays: [DisplayFormat: DateFormatter] = [:]
            for kind in DisplayFormat.allCases {
                displays[kind] = Self.makeEnglishFormatter(kind.pattern)
            }
            displayFormatters = displays
        }

        private static func makeEnglishFormatter(_ format: String) -> DateFormatter {
            let formatter = DateFormatter()
            formatter.locale = Locale(identifier: "en_US_POSIX")
            formatter.calendar = Calendar(identifier: .gregorian)
            formatter.timeZone = .autoupdatingCurrent
            formatter.dateFormat = format
            return formatter
        }

        func parse(_ raw: String) -> ParsedDate? {
            lock.lock()
            defer { lock.unlock() }
            if let hit = parsedCache[raw] { return hit }
            let result = parseUnlocked(raw)
            if parsedCache.count >= Self.maxCacheEntries {
                parsedCache.removeAll(keepingCapacity: true)
            }
            parsedCache[raw] = result
            return result
        }

        func format(_ kind: DisplayFormat, date: Date) -> String {
            lock.lock()
            defer { lock.unlock() }
            guard let formatter = displayFormatters[kind] else { return "" }
            let current = TimeZone.current
            if formatter.timeZone != current { formatter.timeZone = current }
            return formatter.string(from: date)
        }

        private func parseUnlocked(_ raw: String) -> ParsedDate? {
            var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            // RFC-2822 allows a comment after the zone: "… +0100 (CET)".
            if let paren = text.firstIndex(of: "(") {
                text = String(text[..<paren]).trimmingCharacters(in: .whitespaces)
            }
            if let parsed = parseTextUnlocked(text) { return parsed }
            // A weekday Lucina's server did not write in English ("Ven, 6 dic 2026 …"): drop it and try again.
            if let comma = text.firstIndex(of: ",") {
                let rest = String(text[text.index(after: comma)...]).trimmingCharacters(in: .whitespaces)
                return parseTextUnlocked(rest)
            }
            return nil
        }

        private func parseTextUnlocked(_ text: String) -> ParsedDate? {
            guard !text.isEmpty else { return nil }
            for (iso, hasTime) in isoFormatters {
                if let date = iso.date(from: text) {
                    return ParsedDate(date: date, hasTime: hasTime ? text.count > 10 : false)
                }
            }
            let current = TimeZone.current
            for (formatter, hasTime) in parseFormatters {
                if formatter.timeZone != current { formatter.timeZone = current }
                if let date = formatter.date(from: text) {
                    return ParsedDate(date: date, hasTime: hasTime)
                }
            }
            return nil
        }
    }

    private static func parseDate(_ raw: String) -> ParsedDate? {
        FormatterPool.shared.parse(raw)
    }

    private static func formatCached(_ kind: DisplayFormat, _ date: Date) -> String {
        FormatterPool.shared.format(kind, date: date)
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
        guard let expression = cachedRegex(pattern) else { return [] }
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

    /// The page as it goes to the web view. A letter that comes as a whole document is left as it is:
    /// its tables, colors, fonts and images are the layout the sender meant, and a style sheet bolted
    /// on in front of it only undoes spacer tables and painted backgrounds. What it does get is the
    /// two things an iPhone needs and an email never brings — a viewport, and images that fit.
    static func document(forHTML html: String) -> String {
        let body = prepareForRendering(html).trimmingCharacters(in: .whitespacesAndNewlines)
        let head = "<meta charset=\"utf-8\">" + viewport + "<style>" + fitCSS + "</style>"
        if isWholeDocument(body) { return injectingHead(into: body, head: head) }
        // A fragment brings no page of its own: give it a plain, light one, so dark ink stays readable.
        return "<!doctype html><html><head>" + head + "<style>" + fragmentCSS + "</style></head><body>"
            + body + "</body></html>"
    }

    // MARK: Outlook's preprocessor

    /// The letter before it is shown, the way Outlook Mobile hands it to its own web view: the sender's
    /// viewport — which is written for a desk and would lock the page out of scaling — and the markup
    /// that only Word, Outlook on a computer or an old mail program understands.
    static func prepareForRendering(_ html: String) -> String {
        var out = html
        out = replacing(in: out, #"(?is)<meta\b[^>]*\bviewport\b[^>]*>"#, with: "")
        out = unwrappingStyleComments(in: out)
        out = removingMSO(in: out)
        return out
    }

    /// Word writes a whole style sheet inside a comment — `<!--` on one line, `-->` past the last rule —
    /// for the benefit of programs that could not parse CSS. WebKit reads the rules as broken instead,
    /// so the wrappers come off and the rules inside them stay.
    private static func unwrappingStyleComments(in text: String) -> String {
        guard let expression = cachedRegex(#"(?is)<style\b[^>]*>.*?</style>"#) else { return text }
        let full = NSRange(text.startIndex..<text.endIndex, in: text)
        var out = ""
        var cursor = text.startIndex
        for match in expression.matches(in: text, options: [], range: full) {
            guard let whole = Range(match.range, in: text) else { continue }
            out += text[cursor..<whole.lowerBound]
            out += String(text[whole])
                .replacingOccurrences(of: "<!--", with: "")
                .replacingOccurrences(of: "-->", with: "")
            cursor = whole.upperBound
        }
        return out + text[cursor...]
    }

    /// The desktop-only half of a Word or Outlook letter: the Office XML namespace, the rules wrapped in
    /// `<!--[if …mso…]>` that a phone must not read, and the `o:p` paragraph markers Word leaves behind.
    /// A `<!--[if !mso]><!-->` branch is the opposite — it is the part written for us — so only its two
    /// comment wrappers come off, and what is between them renders.
    private static func removingMSO(in text: String) -> String {
        var out = text
        out = replacing(in: out, #"(?is)<!--\[if\s+!mso\s*\]><!--\s*>"#, with: "")
        out = replacing(in: out, #"(?is)<!--\s*<!\[endif\]\s*--\s*>"#, with: "")
        // Word nests these blocks, so the innermost go first: a block never reaches past the next
        // `<!--[if` looking for its `<![endif]-->`, which is what leaves a letter's own words intact.
        let desktopOnly = #"(?is)<!--\[if(?!\s*!)[^\]]*\bmso\b[^\]]*\]>(?:(?!<!--\[if).)*?<!\[endif\]-->"#
        for _ in 0..<4 {
            let peeled = replacing(in: out, desktopOnly, with: "")
            if peeled == out { break }
            out = peeled
        }
        out = replacing(in: out, #"(?is)<xml\b[^>]*>.*?</xml>"#, with: "")
        out = replacing(in: out, #"(?is)<o:OfficeDocumentSettings\b[^>]*>.*?</o:OfficeDocumentSettings>"#, with: "")
        out = replacing(in: out, #"(?is)<w:WordDocument\b[^>]*>.*?</w:WordDocument>"#, with: "")
        out = replacing(in: out, "(?is)<o:p\\s*>(?:&nbsp;|\u{00A0}|[[:space:]])*</o:p>", with: "")
        out = replacing(in: out, #"(?is)</?o:p\b[^>]*>"#, with: "")
        return replacing(in: out, #"(?is)</?w:[a-z0-9]+[^>]*>"#, with: "")
    }

    static func isWholeDocument(_ html: String) -> Bool {
        let lower = html.lowercased()
        return lower.contains("<html") || lower.contains("<!doctype")
    }

    /// The words of an HTML letter, for quoting it in a reply or a forward.
    static func plainText(fromHTML html: String) -> String {
        guard !html.isEmpty else { return "" }
        var out = html
        out = replacing(in: out, #"(?is)<(script|style|head|title)[^>]*>.*?</\1>"#, with: " ")
        out = replacing(in: out, #"(?is)<!--.*?-->"#, with: " ")
        out = replacing(in: out, #"(?i)<br[^>]*>"#, with: "\n")
        out = replacing(in: out, #"(?i)</(p|div|tr|li|ul|ol|table|h[1-6]|blockquote)>"#, with: "\n")
        out = replacing(in: out, #"<[^>]+>"#, with: "")
        out = replacing(in: out, #"(?m)^[ \t]+$"#, with: "")
        return clean(out)
    }

    /// The letter's own markup, with the head placed where a viewport is honored.
    private static func injectingHead(into html: String, head: String) -> String {
        if let after = endOfTag(matching: "<head[^>]*>", in: html) {
            // First in the head: everything the letter says for itself comes after and wins.
            return String(html[..<after]) + head + String(html[after...])
        }
        if let after = endOfTag(matching: "<html[^>]*>", in: html) {
            return html[..<after] + "<head>" + head + "</head>" + html[after...]
        }
        if endOfTag(matching: "<body[^>]*>", in: html) != nil {
            // A document that starts at <body>: WebKit lifts this into the head, where a viewport belongs.
            return "<head>" + head + "</head>" + html
        }
        return head + html
    }

    private static func endOfTag(matching pattern: String, in text: String) -> String.Index? {
        guard let expression = cachedRegex(pattern, options: [.caseInsensitive]),
              let match = expression.firstMatch(in: text, options: [], range: NSRange(text.startIndex..<text.endIndex, in: text)),
              let range = Range(match.range, in: text)
        else { return nil }
        return range.upperBound
    }

    private static func replacing(in text: String, _ pattern: String, with replacement: String) -> String {
        guard let expression = cachedRegex(pattern, options: [.caseInsensitive]) else { return text }
        let full = NSRange(text.startIndex..<text.endIndex, in: text)
        return expression.stringByReplacingMatches(in: text, options: [], range: full, withTemplate: NSRegularExpression.escapedTemplate(for: replacement))
    }

    private final class RegexCache: @unchecked Sendable {
        static let shared = RegexCache()
        private let lock = NSLock()
        private var cache: [String: NSRegularExpression] = [:]

        func regex(_ pattern: String, options: NSRegularExpression.Options) -> NSRegularExpression? {
            let key = "\(options.rawValue):\(pattern)"
            lock.lock()
            defer { lock.unlock() }
            if let existing = cache[key] { return existing }
            guard let compiled = try? NSRegularExpression(pattern: pattern, options: options) else { return nil }
            cache[key] = compiled
            return compiled
        }
    }

    private static func cachedRegex(_ pattern: String, options: NSRegularExpression.Options = []) -> NSRegularExpression? {
        RegexCache.shared.regex(pattern, options: options)
    }

    /// Without a viewport a mail page is laid out for a desk and shrunk to a stamp.
    private static let viewport = "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">"

    /// The rules a whole document is asked to keep, and nothing else: nothing wider than the screen,
    /// nothing stretched out of shape. A letter hides its pictures the way it hides its spacing — a cell
    /// of no width, an image set on a line of no height — so a picture is given a box of its own, and one
    /// that never was sized stays inside its line instead of breaking the sentence in two. The defaults
    /// after them are the ones Outlook Mobile hands a letter to its web view, so that a plain Word or
    /// Exchange document — which says nothing about color or padding — arrives readable rather than as
    /// dark ink on a dark page; anything the letter says for itself is written later and wins. Ours
    /// comes first in the head, so the letter can still overrule all of it.
    private static let fitCSS = """
    img { max-width: 100%; height: auto; }
    img { min-width: 1px; min-height: 1px; }
    img:not([width]):not([height]) { display: inline-block; vertical-align: middle; }
    html { background-color: #ffffff; color-scheme: light; -webkit-text-size-adjust: 100%; }
    body {
      margin: 0; padding: 12px 14px;
      background-color: #ffffff; color: #212121;
      font-family: "Helvetica Neue", Helvetica, sans-serif;
      font-size: 12pt; line-height: 1.5;
      overflow-wrap: break-word;
    }
    a[href], p { overflow-wrap: break-word; }
    pre { white-space: pre-wrap; overflow-x: auto; }
    blockquote { margin: 0px 10px !important; }
    hr { width: 100% !important; }
    ol { padding-inline-start: 2.5em; }
    table[align="center"] { margin-left: auto; margin-right: auto; }
    """

    private static let fragmentCSS = """
    html { color-scheme: light; }
    body {
      margin: 0; padding: 6px 4px 14px;
      font-family: -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif;
      font-size: 15px; line-height: 1.45;
      background-color: #ffffff; color: #1c1c1e;
      overflow-wrap: break-word;
    }
    a { color: #0a84ff; }
    pre { white-space: pre-wrap; overflow-x: auto; }
    blockquote { margin: 0 0 0 12px; padding-left: 12px; border-left: 3px solid rgba(120,120,128,0.36); }
    """
}

// MARK: - The web view

/// An HTML letter, rendered by WebKit in a sandbox: no JavaScript, no storage, and every link
/// leaves for the browser instead of burying the mail under a redirect.
///
/// The view scrolls the page itself rather than sitting with `isScrollEnabled = false` inside a
/// SwiftUI `ScrollView` at a height reported up from `contentSize`: WebKit is then compositing tiles
/// for a frame that never stops changing, and on a real iPhone it paints nothing — the letter is an
/// empty white rectangle. Its own scroller keeps the page painted; the header stays above it.
struct MailBodyWebView: UIViewRepresentable {
    var document: String
    var onLoadingChange: ((Bool) -> Void)?

    /// A letter's own pictures are written the way a web page writes them: `//cdn.example.com/a.png`,
    /// a root-relative `/x.png`, a source with no scheme at all. Those are answered against the page
    /// they came from, and with no page — a nil base — WebKit answers them against `about:blank` and
    /// the letter arrives with holes where its images were.
    static let pageBase = URL(string: "https://mail.getsecretary.tech/")

    func makeCoordinator() -> Coordinator { Coordinator(onLoadingChange: onLoadingChange) }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        let preferences = WKWebpagePreferences()
        preferences.allowsContentJavaScript = false
        configuration.defaultWebpagePreferences = preferences
        // Nothing an email loads may outlive this screen.
        configuration.websiteDataStore = .nonPersistent()
        // A frame of a phone's own from the first layout: a web view built at `.zero` and stretched
        // afterwards is a web view whose first page has no width to be written for.
        let view = WKWebView(frame: CGRect(x: 0, y: 0, width: 390, height: 600), configuration: configuration)
        view.navigationDelegate = context.coordinator
        view.allowsBackForwardNavigationGestures = false
        view.isOpaque = true
        view.backgroundColor = .systemBackground
        view.scrollView.backgroundColor = .systemBackground
        view.scrollView.isScrollEnabled = true
        view.scrollView.alwaysBounceVertical = true
        view.scrollView.contentInsetAdjustmentBehavior = .never
        context.coordinator.onLoadingChange = onLoadingChange
        context.coordinator.notifyLoading(true)
        view.loadHTMLString(document, baseURL: Self.pageBase)
        context.coordinator.loaded = document
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {
        context.coordinator.onLoadingChange = onLoadingChange
        guard context.coordinator.loaded != document else { return }
        context.coordinator.loaded = document
        context.coordinator.notifyLoading(true)
        view.loadHTMLString(document, baseURL: Self.pageBase)
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.navigationDelegate = nil
        view.stopLoading()
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate {
        var loaded: String?
        var onLoadingChange: ((Bool) -> Void)?

        init(onLoadingChange: ((Bool) -> Void)?) {
            self.onLoadingChange = onLoadingChange
        }

        func notifyLoading(_ loading: Bool) {
            let callback = onLoadingChange
            DispatchQueue.main.async { callback?(loading) }
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            notifyLoading(false)
            // Outlook lays a letter out in its own pass rather than trusting the page: a fixed table
            // that carries colspan cells cannot honour its column widths, and a table or a block wider
            // than the phone has to be scaled or clamped. The pass runs in an isolated content world,
            // which — unlike page JavaScript — is ours and goes ahead with the letter's scripts off.
            // The pass measures the phone's width, so a page that lands before SwiftUI has given the
            // view its frame is passed over once the frame has arrived.
            guard webView.bounds.width > 0 else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self, weak webView] in
                    Task { @MainActor in self?.runLayoutPass(on: webView) }
                }
                return
            }
            runLayoutPass(on: webView)
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            notifyLoading(false)
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            notifyLoading(false)
        }

        /// A view with no width cannot be scaled to it: such a letter is left exactly as WebKit laid it
        /// out, rather than shrunk to nothing.
        private func runLayoutPass(on webView: WKWebView?) {
            guard let webView, webView.bounds.width > 0 else { return }
            webView.evaluateJavaScript(Self.outlookLayoutScript, in: nil, in: .defaultClient) { _ in }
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

        /// What Outlook Mobile's rendering pass does to a letter once the page is there: a fixed table
        /// whose cells span columns cannot keep its column widths, a table wider than the phone is
        /// scaled to it inside a box of the scaled height, and a block that is merely too wide is
        /// clamped. Wrapped in a call so nothing of it reaches the page's own scope.
        static let outlookLayoutScript = """
        (function () {
            var root = document.documentElement;
            var available = Math.max(root ? root.clientWidth : 0, window.innerWidth || 0);

            function ancestors(node, pick) {
                for (var p = node.parentNode; p; p = p.parentNode) { if (pick(p)) return p; }
                return null;
            }
            function inTable(node) { return ancestors(node, function (p) { return p.tagName === 'TABLE'; }); }
            function inScaledWrapper(node) {
                return ancestors(node, function (p) {
                    return p.getAttribute && p.getAttribute('data-mail-scaled') === '1';
                });
            }

            var tables = Array.prototype.slice.call(document.getElementsByTagName('table'));
            tables.forEach(function (table) {
                if (window.getComputedStyle(table).tableLayout !== 'fixed') return;
                var columns = 0, uneven = false, spans = false;
                Array.prototype.forEach.call(table.rows, function (row) {
                    var count = 0;
                    Array.prototype.forEach.call(row.cells, function (cell) {
                        var span = parseInt(cell.getAttribute('colspan'), 10);
                        span = span > 0 ? span : 1;
                        if (span > 1) spans = true;
                        count += span;
                    });
                    if (columns > 0 && count > 0 && count !== columns) uneven = true;
                    columns = Math.max(columns, count);
                });
                if (spans || uneven) table.style.setProperty('table-layout', 'auto', 'important');
            });

            if (available > 0) {
                tables.forEach(function (table) {
                    if (inTable(table) || inScaledWrapper(table) || !table.parentNode) return;
                    var rect = table.getBoundingClientRect();
                    var width = Math.max(rect.width, table.scrollWidth || 0);
                    if (width <= available + 2) return;
                    var ratio = Math.max(available / width, 0.25);
                    var wrapper = document.createElement('div');
                    wrapper.setAttribute('data-mail-scaled', '1');
                    wrapper.style.setProperty('overflow', 'hidden');
                    wrapper.style.setProperty('width', '100%');
                    wrapper.style.setProperty('height', Math.ceil(rect.height * ratio) + 'px');
                    table.parentNode.insertBefore(wrapper, table);
                    wrapper.appendChild(table);
                    table.style.setProperty('transform-origin', 'top left');
                    table.style.setProperty('transform', 'scale(' + ratio + ')');
                });
                Array.prototype.forEach.call(document.getElementsByTagName('div'), function (div) {
                    if (inScaledWrapper(div)) return;
                    if (div.getBoundingClientRect().width <= available) return;
                    div.style.setProperty('max-width', '100%', 'important');
                    div.style.setProperty('box-sizing', 'border-box', 'important');
                });
            }
            return document.body ? document.body.getBoundingClientRect().height : 0;
        })();
        """
    }
}
