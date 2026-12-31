import Foundation

/// A film of the Theater: the player's item and when the library got it. `MediaItem` carries no date of
/// its own and *Recently added* is the newest by `created_at`, so the screen keeps the two together.
struct TheaterFilm: Identifiable, Hashable, Sendable {
    let film: MediaItem
    /// The library's `created_at`, nil when the server did not say it.
    let addedAt: Date?

    var id: String { film.id }
}

/// A film folder, as the server names it, with its films in title order.
struct TheaterFolder: Identifiable, Hashable, Sendable {
    let id: String
    let title: String
    var films: [TheaterFilm]
}

/// One shelf of the Theater: a title, its films, and whether it offers *See all*. The two built-in
/// shelves are never chosen in the pills, so *See all* is only ever a folder's.
struct TheaterShelf: Identifiable, Hashable, Sendable {
    static let continueID = "continue"
    static let recentID = "recent"

    let id: String
    /// The shelf's own words, or a folder's name as the server gives it.
    let title: String
    let films: [TheaterFilm]
    let showsAll: Bool
    /// The title is a folder's name and nobody wrote it: shown as the server gave it and never looked up in
    /// the app's catalog, which is full of words like *Resume* and *Search films* (TC-C071 fix2). The two
    /// built-in shelves are the app's own words and stay localized.
    var verbatim = false
}

/// What the page shows: every film, or one folder's.
enum TheaterChoice: Hashable, Sendable {
    case all
    case folder(String)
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

    /// The pills under the title bar: `All`, then one per folder, biggest first.
    static func choices(_ folders: [TheaterFolder]) -> [TheaterChoice] {
        [.all] + folders.map { TheaterChoice.folder($0.id) }
    }

    /// The film to go on with: the most recently watched unfinished one, else the newest film.
    static func hero(all: [TheaterFilm], resumed: [TheaterFilm]) -> TheaterFilm? {
        resumed.first ?? newest(all)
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
    /// *Recently added* when the library holds more than twelve, then one shelf per folder. `newest` is the
    /// library newest first, which the page keeps from its last change; nil is a caller that has not worked
    /// it out — a test — and it is worked out here.
    static func shelves(all: [TheaterFilm], resumed: [TheaterFilm], folders: [TheaterFolder], hero: TheaterFilm?,
                        newest: [TheaterFilm]? = nil) -> [TheaterShelf] {
        var shelves: [TheaterShelf] = []
        let left = resumed.filter { $0.id != hero?.id }
        if !left.isEmpty {
            shelves.append(TheaterShelf(id: TheaterShelf.continueID, title: "Continue watching", films: left, showsAll: false))
        }
        if all.count > recentLimit {
            shelves.append(TheaterShelf(id: TheaterShelf.recentID, title: "Recently added",
                                        films: Array((newest ?? newestFirst(all)).prefix(recentLimit)), showsAll: false))
        }
        for folder in folders where !folder.films.isEmpty {
            shelves.append(TheaterShelf(id: folder.id, title: folder.title, films: folder.films,
                                        showsAll: true, verbatim: true))
        }
        return shelves
    }

    /// Whether a film's title says what the owner typed: anywhere in it, whatever the case (as today).
    static func matches(_ film: TheaterFilm, query: String) -> Bool {
        let q = query.trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return true }
        return film.film.title.localizedCaseInsensitiveContains(q)
    }

    /// The shelves under a search: the films that match, and a shelf left with nothing goes away. A shelf
    /// keeps what it is — a folder's own name stays the server's, not a catalog lookup.
    static func filtered(_ shelves: [TheaterShelf], query: String) -> [TheaterShelf] {
        shelves.map { TheaterShelf(id: $0.id, title: $0.title, films: $0.films.filter { matches($0, query: query) },
                                   showsAll: $0.showsAll, verbatim: $0.verbatim) }
            .filter { !$0.films.isEmpty }
    }

    /// The films of the choice the owner picked, with the search on them. A folder that is not there yet
    /// (still reading, or gone) shows nothing rather than the whole library.
    static func films(for choice: TheaterChoice, in folders: [TheaterFolder], all: [TheaterFilm], query: String) -> [TheaterFilm] {
        let chosen: [TheaterFilm]
        switch choice {
        case .all: chosen = all
        case let .folder(id): chosen = folders.first { $0.id == id }?.films ?? []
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
}
