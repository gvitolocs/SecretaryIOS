import Foundation

/// A film of the Theater: the player's item and when the library got it. `MediaItem` carries no date of
/// its own and *Recently added* is the newest by `created_at`, so the screen keeps the two together.
struct TheaterFilm: Identifiable, Hashable, Sendable {
    let film: MediaItem
    /// The library's `created_at`, nil when the server did not say it.
    let addedAt: Date?

    var id: String { film.id }
}

/// A film folder, as the server names it, with its films in title order. The folder is what the server
/// answered: files, which the page groups into films when it shows them.
struct TheaterFolder: Identifiable, Hashable, Sendable {
    let id: String
    let title: String
    var films: [TheaterFilm]
}

/// One film as the owner counts it (TC-C086): the files that are this film — its editions — and the one a
/// press plays. A server that says nothing about films gives one file per film, and the card is that file.
struct TheaterMovie: Identifiable, Hashable, Sendable {
    /// The server's `film.key`, or the file's own id when the server gives no film.
    let key: String
    /// The film's name: `film.name`, or the title before " - " where the server says nothing.
    let name: String
    /// What the server says about this film; nil when it says nothing, which is what tells the card to show
    /// the file's own title and edition as it always did.
    let film: MediaFilm?
    /// The editions, in the order the files came: the page keeps its files by title.
    let editions: [TheaterFilm]
    /// The file a press plays. Its picture, length and saved minute are the card's; every file keeps its own
    /// progress, and this is the one the owner sees.
    let playing: TheaterFilm

    var id: String { key }
    var series: MediaSeries? { film?.series }
    var year: Int? { film?.year }
    /// The film's place in its series, when the server knows it: the number the series' page shows.
    var place: Int? { series?.order }
    /// More than one file, so the card's menu and the film's page have a *Version* to offer.
    var hasVersions: Bool { editions.count > 1 }

    /// Whether this film is the file the owner asked for: a `/films/play/<id>` link, a saved minute.
    func contains(_ fileID: String) -> Bool { editions.contains { $0.id == fileID } }
}

/// One shelf of the Theater: a title, its films, and whether it offers *See all*. The two built-in
/// shelves are never chosen in the pills, so *See all* is only ever a folder's or a series' — and what it
/// opens is on the shelf, because a shelf id is a folder's or a series' and the two are not the same pill.
struct TheaterShelf: Identifiable, Hashable, Sendable {
    static let continueID = "continue"
    static let recentID = "recent"

    let id: String
    /// The shelf's own words, or a folder's or a series' name as the server gives it.
    let title: String
    let films: [TheaterMovie]
    let showsAll: Bool
    /// The title is a folder's or a series' name and nobody wrote it: shown as the server gave it and never
    /// looked up in the app's catalog, which is full of words like *Resume* and *Search films* (TC-C071
    /// fix2). The two built-in shelves are the app's own words and stay localized.
    var verbatim = false
    /// What *See all* opens: that folder's pill, or that series' (TC-C086). nil for the built-in shelves.
    var opens: TheaterChoice?

    /// A series' films: the page shows it as one tile, and the series' own page has the films (TC-C093).
    var isSeries: Bool {
        if case .series = opens { return true }
        return false
    }

    init(id: String, title: String, films: [TheaterMovie], showsAll: Bool, verbatim: Bool = false,
         opens: TheaterChoice? = nil) {
        self.id = id
        self.title = title
        self.films = films
        self.showsAll = showsAll
        self.verbatim = verbatim
        self.opens = opens
    }

    /// A shelf built from the files of a folder: they are grouped into films here, so a caller hands in what
    /// the server gave. `watched` says which file of a film plays.
    init(id: String, title: String, films: [TheaterFilm], showsAll: Bool, verbatim: Bool = false,
         opens: TheaterChoice? = nil, watched: [String] = []) {
        self.init(id: id, title: title, films: TheaterRules.movies(from: films, watched: watched),
                  showsAll: showsAll, verbatim: verbatim, opens: opens)
    }
}

/// What the page shows: every film, one folder's, or one series' (TC-C086).
enum TheaterChoice: Hashable, Sendable {
    case all
    case folder(String)
    case series(String)
}

/// One folder's read as it lands on the page. Only a read made to the end is the folder's answer: a folder
/// whose pages could not be read, or whose read was cancelled with the page, holds films that are part of a
/// folder and a title that is as likely the old one. The two are told apart because the owner hears about
/// one of them and not the other (TC-C071 fix2).
struct TheaterRead: Hashable, Sendable {
    let id: String
    let title: String
    let films: [TheaterFilm]
    /// The line the owner reads about a read that could not be made; nil when the read was made.
    var problem: String?
    /// It stopped because the page went away. Nothing to tell the owner, and nothing to land.
    var cancelled = false

    /// Whether the read answered for the whole folder, as the server says it now.
    var complete: Bool { problem == nil && !cancelled }
}

/// The Theater's rules, out of the view (TC-C071): which film the hero is, which shelves show and in
/// which order, how the folders arrive, and what the one line under a title says. Nothing here reads a
/// view, so a test holds every one of them.
enum TheaterRules {
    /// How many films *Recently added* shows, and the size of the library that turns the shelf on.
    static let recentLimit = 12
    /// What separates a title from its edition: "Up - Dansk dub + Dansk subs".
    static let editionSplit = " - "

    /// The folders the Theater reads: the owner's own, with something in, biggest first as the server
    /// counted them. This is the fixed order the page keeps, whatever order the reads come back in.
    static func ordered(_ albums: [GalleryAlbum]) -> [GalleryAlbum] {
        albums.filter { $0.systemKey == nil && $0.count > 0 }.sorted { $0.count > $1.count }
    }

    /// The folders that have arrived, in the fixed order. A folder that arrives late takes its place in
    /// that order instead of pushing the ones already on the page down.
    static func arranged(_ arrived: [TheaterFolder], in order: [String]) -> [TheaterFolder] {
        var rank: [String: Int] = [:]
        for (at, id) in order.enumerated() { rank[id] = at }
        return arrived.sorted { (rank[$0.id] ?? Int.max) < (rank[$1.id] ?? Int.max) }
    }

    /// The page after one folder's read lands, in the fixed order. A read made to the end is the folder as
    /// the server says it now, even when it says nothing: a folder emptied is a shelf that goes away. A
    /// read with a problem, or one that was cancelled, is not the folder's answer — the folder already on
    /// the page stays exactly as it is, so a shelf does not disappear because a refresh could not be made
    /// — and the films such a read did get land only where that folder was not on the page yet.
    static func landed(_ arrived: [TheaterFolder], in order: [String], _ read: TheaterRead) -> [TheaterFolder] {
        let known = arrived.firstIndex { $0.id == read.id }
        guard read.complete || known == nil else { return arranged(arrived, in: order) }
        let folder = TheaterFolder(id: read.id, title: read.title, films: read.films)
        var landed = arrived
        if let at = known { landed[at] = folder } else { landed.append(folder) }
        return arranged(landed, in: order)
    }

    /// The pills under the title bar: `All`, then one per series the page's films belong to, then one per
    /// folder, biggest first (TC-C086).
    static func choices(_ folders: [TheaterFolder], series: [MediaSeries] = []) -> [TheaterChoice] {
        [.all] + series.map { TheaterChoice.series($0.id) } + folders.map { TheaterChoice.folder($0.id) }
    }

    /// The film to go on with: the most recently watched unfinished one, else the newest film. The films are
    /// grouped from the files, so the hero is a film and not one of its editions.
    static func hero(all: [TheaterFilm], resumed: [TheaterFilm], watched: [String] = []) -> TheaterMovie? {
        let films = movies(from: all, watched: watched + resumed.map(\.id))
        if let next = resumed.first, let film = films.first(where: { $0.contains(next.id) }) { return film }
        guard let last = newest(all) else { return nil }
        return films.first(where: { $0.contains(last.id) })
    }

    /// The films the player says are started and unfinished, in the order it gave them (newest first),
    /// and none it does not know: a film that left the library is not on the page.
    static func resumed(all: [TheaterFilm], recentIDs: [String]) -> [TheaterFilm] {
        var byId: [String: TheaterFilm] = [:]
        for film in all { byId[film.id] = film }
        return recentIDs.compactMap { byId[$0] }
    }

    /// The newest film by `created_at`, and the first of the list when the server gave no date at all.
    static func newest(_ films: [TheaterFilm]) -> TheaterFilm? {
        var best: (film: TheaterFilm, at: Date)?
        for film in films {
            guard let at = film.addedAt else { continue }
            if best == nil || at > best!.at { best = (film, at) }
        }
        return best?.film ?? films.first
    }

    /// Newest first by `created_at`, the films without a date last and in the order they came.
    static func newestFirst(_ films: [TheaterFilm]) -> [TheaterFilm] {
        films.enumerated()
            .sorted { a, b in
                switch (a.element.addedAt, b.element.addedAt) {
                case let (.some(x), .some(y)): return x > y
                case (.some, nil): return true
                case (nil, .some): return false
                case (nil, nil): return a.offset < b.offset
                }
            }
            .map(\.element)
    }

    /// The shelves of the *All* page, in order: *Continue watching* when there is one besides the hero,
    /// *Recently added* when the library holds more than twelve films, then one shelf per series, then one per
    /// folder. `newest` is the library newest first, which the page keeps from its last change; nil is a
    /// caller that has not worked it out — a test — and it is worked out here. `listed` is the ids of the
    /// server's series table in its order, and `watched` the files the owner has played, the last first.
    static func shelves(all: [TheaterFilm], resumed: [TheaterFilm], folders: [TheaterFolder], hero: TheaterFilm?,
                        newest: [TheaterFilm]? = nil, listed: [String] = [],
                        watched: [String] = []) -> [TheaterShelf] {
        let played = watched + resumed.map(\.id)
        let films = movies(from: all, watched: played)
        var shelves: [TheaterShelf] = []
        let heroFilm = hero.flatMap { h in films.first { $0.contains(h.id) } }
        let left = continued(films, resumed: resumed.filter { $0.id != hero?.id })
            .filter { $0.key != heroFilm?.key }
        if !left.isEmpty {
            shelves.append(TheaterShelf(id: TheaterShelf.continueID, title: "Continue watching", films: left,
                                        showsAll: false))
        }
        if films.count > recentLimit {
            let added = movies(from: newest ?? newestFirst(all), watched: played)
            shelves.append(TheaterShelf(id: TheaterShelf.recentID, title: "Recently added",
                                        films: Array(added.prefix(recentLimit)), showsAll: false))
        }
        for one in series(of: films, listed: listed) {
            shelves.append(TheaterShelf(id: one.id, title: one.name,
                                        films: inOrder(films.filter { $0.series?.id == one.id }),
                                        showsAll: true, verbatim: true, opens: .series(one.id)))
        }
        for folder in folders where !folder.films.isEmpty {
            shelves.append(TheaterShelf(id: folder.id, title: folder.title, films: folder.films,
                                        showsAll: true, verbatim: true, opens: .folder(folder.id),
                                        watched: played))
        }
        return shelves
    }

    /// The files of a film, grouped into the films the owner counts (TC-C086): every file with the same
    /// `film.key` is one film, and a file the server says nothing about is a film of its own. A film stands
    /// where its first file stands, so a library of files the server says nothing about is grouped exactly as
    /// it was listed. `watched` is the files the owner has played, the last first.
    static func movies(from files: [TheaterFilm], watched: [String] = []) -> [TheaterMovie] {
        var keys: [String] = []
        var editions: [String: [TheaterFilm]] = [:]
        var named: [String: MediaFilm] = [:]
        editions.reserveCapacity(files.count)
        for file in files {
            let key = file.film.film?.key ?? file.id
            if editions[key] == nil { keys.append(key) }
            editions[key, default: []].append(file)
            if named[key] == nil, let film = file.film.film { named[key] = film }
        }
        var films: [TheaterMovie] = []
        films.reserveCapacity(keys.count)
        for key in keys {
            let group = editions[key] ?? []
            let film = named[key]
            // A group always has a file, so `playing` always names one; a film with no file is not a film.
            guard let playing = playing(group, watched: watched) else { continue }
            films.append(TheaterMovie(key: key, name: name(of: film, file: playing), film: film,
                                      editions: group, playing: playing))
        }
        return films
    }

    /// The name on the card: the film's own clean name, or the title before " - " where the server gives none.
    static func name(of film: MediaFilm?, file: TheaterFilm) -> String {
        if let film, !film.name.isEmpty { return film.name }
        return split(file.film.title).name
    }

    /// The file a press plays: the edition the owner watched last, else the edition the words say the owner
    /// can read, else the first by name. nil is a film with no file, which the page cannot make.
    static func playing(_ editions: [TheaterFilm], watched: [String]) -> TheaterFilm? {
        for id in watched {
            if let played = editions.first(where: { $0.id == id }) { return played }
        }
        if let readable = editions.first(where: { hasSubtitles($0) }) { return readable }
        return editions.min { byName($0.film.title, $1.film.title) }
    }

    /// The words that tell this file from another of the same film: the server's `edition`, or the title after
    /// " - ", or nil when nothing says. The *Version* menu says the file's title when nothing says.
    static func editionWords(_ file: TheaterFilm) -> String? {
        if let edition = file.film.film?.edition, !edition.isEmpty { return edition }
        if let edition = split(file.film.title).edition, !edition.isEmpty { return edition }
        return nil
    }

    /// The edition's own words say the owner can read the film: *Dansk subs*, *undertekster*.
    static func hasSubtitles(_ file: TheaterFilm) -> Bool {
        guard let words = editionWords(file)?.lowercased() else { return false }
        return words.contains("sub") || words.contains("undertekst")
    }

    /// A series' films in their place in it: the films the server put somewhere come first, in that place;
    /// the rest follow by year and then by name, a film without a year after the ones that have one.
    static func inOrder(_ films: [TheaterMovie]) -> [TheaterMovie] {
        films.enumerated().sorted { stands($0.element, $0.offset, before: $1.element, $1.offset) }.map(\.element)
    }

    /// Whether one film stands before another in its series: the place, then the year, then the name, and the
    /// order it came in when the server says nothing about either.
    private static func stands(_ a: TheaterMovie, _ at: Int, before b: TheaterMovie, _ bt: Int) -> Bool {
        switch (a.place, b.place) {
        case let (x?, y?) where x != y: return x < y
        case (.some, .none): return true
        case (.none, .some): return false
        default: break
        }
        switch (a.year, b.year) {
        case let (x?, y?) where x != y: return x < y
        case (.some, .none): return true
        case (.none, .some): return false
        default: break
        }
        if byName(a.name, b.name) { return true }
        if byName(b.name, a.name) { return false }
        return at < bt
    }

    /// The series the page's films belong to, in the order the server's table gives them (`listed`: the ids,
    /// in that order). A series the table does not name — nobody could read it, or the film came after it —
    /// follows the rest by name. A series of one film is a series.
    static func series(of films: [TheaterMovie], listed: [String]) -> [MediaSeries] {
        var oneById: [String: MediaSeries] = [:]
        var order: [String] = []
        for film in films {
            guard let one = film.series, oneById[one.id] == nil else { continue }
            oneById[one.id] = one
            order.append(one.id)
        }
        return order.enumerated()
            .sorted { a, b in
                let (ra, rb) = (rank(a.element, in: listed), rank(b.element, in: listed))
                if ra != rb { return ra < rb }
                let (na, nb) = (oneById[a.element]!.name, oneById[b.element]!.name)
                if byName(na, nb) { return true }
                if byName(nb, na) { return false }
                return a.offset < b.offset
            }
            .map { oneById[$0.element]! }
    }

    /// The films to go on with, in the player's order: a film is one when any of its files has a saved minute,
    /// and it stands where the first of those files stands.
    static func continued(_ films: [TheaterMovie], resumed: [TheaterFilm]) -> [TheaterMovie] {
        var picked: [TheaterMovie] = []
        var seen = Set<String>()
        for file in resumed {
            guard let film = films.first(where: { $0.contains(file.id) }),
                  seen.insert(film.key).inserted else { continue }
            picked.append(film)
        }
        return picked
    }

    /// Where an id stands in an order; the end for one the order does not name.
    private static func rank(_ id: String, in order: [String]) -> Int {
        order.firstIndex(of: id) ?? Int.max
    }

    /// By the name as the owner reads it: 2 before 10, whatever the case.
    private static func byName(_ a: String, _ b: String) -> Bool {
        a.localizedStandardCompare(b) == .orderedAscending
    }

    /// Whether a film's card says what the owner typed: the film's clean name, its series' name, or the title
    /// of any of its files — anywhere in it, whatever the case. A film answers once however many of its files
    /// the word is in, because the card is the film (TC-C086).
    static func matches(_ movie: TheaterMovie, query: String) -> Bool {
        let q = query.trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return true }
        if movie.name.localizedCaseInsensitiveContains(q) { return true }
        if let one = movie.series, one.name.localizedCaseInsensitiveContains(q) { return true }
        return movie.editions.contains { $0.film.title.localizedCaseInsensitiveContains(q) }
    }

    /// Whether a file's title says what the owner typed (as a card searched before a film had editions).
    static func matches(_ film: TheaterFilm, query: String) -> Bool {
        let q = query.trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return true }
        return film.film.title.localizedCaseInsensitiveContains(q)
    }

    /// The shelves under a search: the films that match, and a shelf left with nothing goes away. A shelf
    /// keeps what it is — a folder's or a series' own name stays the server's, not a catalog lookup.
    static func filtered(_ shelves: [TheaterShelf], query: String) -> [TheaterShelf] {
        shelves.map { TheaterShelf(id: $0.id, title: $0.title, films: $0.films.filter { matches($0, query: query) },
                                   showsAll: $0.showsAll, verbatim: $0.verbatim, opens: $0.opens) }
            .filter { !$0.films.isEmpty }
    }

    /// The films of the choice the owner picked, with the search on them. A folder that is not there yet
    /// (still reading, or gone) shows nothing rather than the whole library, and a series shows its films in
    /// their place in it.
    static func films(for choice: TheaterChoice, in folders: [TheaterFolder], all: [TheaterFilm], query: String,
                      watched: [String] = []) -> [TheaterMovie] {
        let chosen: [TheaterMovie]
        switch choice {
        case .all:
            chosen = movies(from: all, watched: watched)
        case let .folder(id):
            chosen = movies(from: folders.first { $0.id == id }?.films ?? [], watched: watched)
        case let .series(id):
            chosen = inOrder(movies(from: all, watched: watched).filter { $0.series?.id == id })
        }
        return chosen.filter { matches($0, query: query) }
    }

    /// "Up - Dansk dub + Dansk subs" → "Up" and the edition. Only the first " - " splits: a title with a
    /// second one keeps it in the edition (the web's `splitTitle` does the same).
    static func split(_ title: String) -> (name: String, edition: String?) {
        guard let range = title.range(of: editionSplit) else { return (title, nil) }
        return (String(title[..<range.lowerBound]), String(title[range.upperBound...]))
    }

    /// The one quiet line under a title: what is left of the film, or its length, then the edition.
    static func detail(remaining: String?, length: String?, edition: String?) -> String {
        var parts: [String] = []
        if let remaining { parts.append(remaining) } else if let length { parts.append(length) }
        if let edition { parts.append(edition) }
        return parts.joined(separator: " · ")
    }

    /// The one quiet line under a film's name (TC-C086): the year and the length, and what is left of it when
    /// the player has a minute saved. The editions' own words are not on this line — with more than one file
    /// they are the *Version* menu's, and the line stays the film's.
    static func detail(year: Int?, remaining: String?, length: String?) -> String {
        var parts: [String] = []
        if let year { parts.append(String(year)) }
        if let remaining { parts.append(remaining) } else if let length { parts.append(length) }
        return parts.joined(separator: " · ")
    }

    /// A length as the owner says it: "2 h 11 min", "2 h", "44 min" (TC-C093). Whole minutes, and never less
    /// than one of them; nil where there is no length to say.
    static func span(_ seconds: TimeInterval) -> String? {
        guard seconds.isFinite, seconds > 0 else { return nil }
        let minutes = max(1, Int((seconds / 60).rounded()))
        let (hours, rest) = (minutes / 60, minutes % 60)
        if hours == 0 { return String(localized: "\(minutes) min") }
        if rest == 0 { return String(localized: "\(hours) h") }
        return String(localized: "\(hours) h \(rest) min")
    }

    /// The quiet line of a card, a row and the opener: the year, and what is left of the film or how long it
    /// is. Where the server says nothing about films it is the length and the edition after " - ".
    static func line(of movie: TheaterMovie, progress: Double?, showsRemaining: Bool) -> String {
        let file = movie.playing.film
        var remaining: String?
        if showsRemaining, let progress, progress < 1, let length = file.duration,
           let left = span(length * (1 - progress)) {
            remaining = String(localized: "\(left) left")
        }
        let length = file.duration.flatMap { span($0) }
        if let film = movie.film { return detail(year: film.year, remaining: remaining, length: length) }
        return detail(remaining: remaining, length: length, edition: split(file.title).edition)
    }

    /// Whether these are a show's episodes and not films: the server names an episode "Episode 2" and gives
    /// it a place (the series' contract). Only the word that counts them hangs on it.
    static func isShow(_ films: [TheaterMovie]) -> Bool {
        !films.isEmpty && films.allSatisfy { $0.place != nil && $0.name.hasPrefix("Episode ") }
    }
}
