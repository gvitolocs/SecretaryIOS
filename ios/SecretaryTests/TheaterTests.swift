import SwiftUI
import XCTest
@testable import Secretary

/// The Theater's rules (TC-C071): the film the hero is, which shelves show and in which order, the order
/// the folders arrive in, what the pills hold, and the one line under a title. All of it is pure in
/// `TheaterRules`, so the page and the cards can only say what these say.
@MainActor
final class TheaterTests: XCTestCase {
    private func film(_ id: String, _ title: String, added: String? = nil, durationMs: Int? = 5_400_000) -> TheaterFilm {
        TheaterFilm(film: MediaItem(id: id, kind: "video", title: title, durationMs: durationMs),
                    addedAt: added.flatMap(GalleryFormat.parse))
    }

    private func album(_ id: String, _ title: String, count: Int, system: String? = nil) -> GalleryAlbum {
        GalleryAlbum(id: id, title: title, systemKey: system, coverItem: nil, count: count)
    }

    private func folder(_ id: String, _ title: String, _ films: [TheaterFilm]) -> TheaterFolder {
        TheaterFolder(id: id, title: title, films: films)
    }

    // MARK: The hero

    func testTheHeroIsTheFilmToGoOnWith() {
        let a = film("a", "Arrival", added: "2026-01-01T10:00:00Z")
        let b = film("b", "Blade Runner", added: "2026-03-01T10:00:00Z")
        let c = film("c", "Dune", added: "2026-02-01T10:00:00Z")
        let all = [a, b, c]
        // The most recently watched unfinished one comes before the newest film, whatever order the
        // library's list is in.
        XCTAssertEqual(TheaterRules.hero(all: all, resumed: [c, a])?.id, "c")
        // With nothing on the way, the newest film in the library.
        XCTAssertEqual(TheaterRules.hero(all: all, resumed: [])?.id, "b")
        XCTAssertNil(TheaterRules.hero(all: [], resumed: []))
    }

    func testTheNewestFilmWithoutADateIsTheFirstOfTheList() {
        let a = film("a", "A")
        let b = film("b", "B")
        let c = film("c", "C", added: "2020-05-05T10:00:00Z")
        // A date anywhere in the library wins over a list with none: the server said when that one came.
        XCTAssertEqual(TheaterRules.newest([a, b, c])?.id, "c")
        // Nothing is dated, so there is no "newest" to name and the page takes the first film.
        XCTAssertEqual(TheaterRules.newest([a, b])?.id, "a")
        XCTAssertNil(TheaterRules.newest([]))
    }

    func testTheResumedFilmsKeepThePlayersOrderAndDropTheOnesThatAreGone() {
        let a = film("a", "A")
        let b = film("b", "B")
        XCTAssertEqual(TheaterRules.resumed(all: [a, b], recentIDs: ["b", "a", "gone"]).map(\.id), ["b", "a"],
                       "newest first, and a film the library no longer has is not on the page")
    }

    // MARK: The shelves

    func testContinueWatchingShowsOnlyWhenThereIsOneBesidesTheHero() {
        let a = film("a", "A")
        let b = film("b", "B")
        let folders = [folder("f-1", "Film", [a, b])]

        let withTwo = TheaterRules.shelves(all: [a, b], resumed: [a, b], folders: folders, hero: a)
        XCTAssertEqual(withTwo.first?.id, TheaterShelf.continueID)
        XCTAssertEqual(withTwo.first?.films.map(\.id), ["b"], "the hero is not shown twice")
        XCTAssertFalse(withTwo.first!.showsAll, "the built-in shelves have no grid to open")

        // The only unfinished film is the hero: there is nothing left to continue with.
        let onlyHero = TheaterRules.shelves(all: [a, b], resumed: [a], folders: folders, hero: a)
        XCTAssertFalse(onlyHero.contains { $0.id == TheaterShelf.continueID })
    }

    func testRecentlyAddedIsTheTwelveNewestOfALibraryBiggerThanTwelve() throws {
        // f1 came first and f13 last, so the twelve newest are f13 down to f2 and f1 is out.
        let dated = (1...13).map { film("f\($0)", "Film \($0)", added: "2026-01-\(String(format: "%02d", $0))T10:00:00Z") }
        let shelves = TheaterRules.shelves(all: dated, resumed: [], folders: [folder("f-1", "Film", dated)], hero: dated.first)
        let recent = try XCTUnwrap(shelves.first { $0.id == TheaterShelf.recentID })
        XCTAssertEqual(recent.films.count, 12, "the twelve newest")
        XCTAssertEqual(recent.films.first?.id, "f13")
        XCTAssertEqual(recent.films.last?.id, "f2")
        XCTAssertFalse(recent.films.contains { $0.id == "f1" })

        // A library of twelve is not "recently added" news: the shelf waits until there is more than that.
        let exactlyTwelve = Array(dated.prefix(12))
        let quiet = TheaterRules.shelves(all: exactlyTwelve, resumed: [], folders: [folder("f-1", "Film", exactlyTwelve)], hero: nil)
        XCTAssertFalse(quiet.contains { $0.id == TheaterShelf.recentID })
    }

    func testRecentlyAddedOrdersByCreatedAtAndKeepsTheUndatedLast() {
        let old = film("old", "Old", added: "2020-01-01T10:00:00Z")
        let new = film("new", "New", added: "2026-06-01T10:00:00Z")
        let mid = film("mid", "Mid", added: "2023-06-01T10:00:00Z")
        let none1 = film("n1", "None one")
        let none2 = film("n2", "None two")
        XCTAssertEqual(TheaterRules.newestFirst([old, none1, new, none2, mid]).map(\.id), ["new", "mid", "old", "n1", "n2"])
    }

    func testRecentlyAddedShowsTheOrderThePageKeepsAndNotOneWorkedOutAgain() throws {
        let dated = (1...13).map { film("f\($0)", "Film \($0)", added: "2026-01-\(String(format: "%02d", $0))T10:00:00Z") }
        // The page keeps the newest order from its last change and hands it in. This one is oldest first, so
        // what shows is the twelve first of it: proof the shelf took the given order rather than sorting.
        let shelves = TheaterRules.shelves(all: dated, resumed: [], folders: [folder("f-1", "Film", dated)],
                                           hero: nil, newest: dated)
        let recent = try XCTUnwrap(shelves.first { $0.id == TheaterShelf.recentID })
        XCTAssertEqual(recent.films.map(\.id), (1...12).map { "f\($0)" })
    }

    func testEveryFolderGetsItsShelfInOrderAndOnlyItsShelfOffersSeeAll() {
        let a = film("a", "A")
        let b = film("b", "B")
        let folders = [folder("big", "Dansk film", [a, b]), folder("small", "Film", [film("c", "C")]), folder("none", "Empty", [])]
        let shelves = TheaterRules.shelves(all: [a, b], resumed: [], folders: folders, hero: nil)
        XCTAssertEqual(shelves.map(\.id), ["big", "small"], "one per folder, the order the page shows them in, and none without films")
        XCTAssertEqual(shelves.map(\.title), ["Dansk film", "Film"], "the folder's own name as the server gives it")
        XCTAssertEqual(shelves.map(\.showsAll), [true, true])
    }

    // MARK: The order the folders arrive in

    func testTheFoldersAreOrderedBySizeAndTheOwnerReadsAreFiltered() {
        let albums = [album("small", "Film", count: 4), album("sys", "Favorites", count: 99, system: "favorites"),
                      album("big", "Dansk film", count: 40), album("empty", "Later", count: 0)]
        XCTAssertEqual(TheaterRules.ordered(albums).map(\.id), ["big", "small"],
                       "biggest first, no system album, nothing empty")
    }

    func testAFolderThatArrivesLateTakesItsPlaceInTheFixedOrder() {
        let order = ["big", "mid", "small"]
        // The small folder came back first because its read was the quickest; the page does not reshuffle.
        var arrived: [TheaterFolder] = []
        arrived.append(folder("small", "Small", []))
        XCTAssertEqual(TheaterRules.arranged(arrived, in: order).map(\.id), ["small"])
        arrived.append(folder("big", "Big", []))
        XCTAssertEqual(TheaterRules.arranged(arrived, in: order).map(\.id), ["big", "small"])
        arrived.append(folder("mid", "Mid", []))
        XCTAssertEqual(TheaterRules.arranged(arrived, in: order).map(\.id), ["big", "mid", "small"])
    }

    // MARK: A read landing

    /// A read that did not answer is one of two facts: a read that could not be made, which the owner hears
    /// about, and a read that stopped because the page went away, which says nothing at all. Both are told
    /// here as themselves, not as one "incomplete" flag (TC-C071 fix2).
    private func read(_ id: String, _ title: String, _ films: [TheaterFilm], problem: String? = nil,
                      cancelled: Bool = false) -> TheaterRead {
        TheaterRead(id: id, title: title, films: films, problem: problem, cancelled: cancelled)
    }

    func testARefreshThatCouldNotBeMadeKeepsTheShelfItWas() {
        let a = film("a", "A")
        let b = film("b", "B")
        let c = film("c", "C")
        let onThePage = [folder("big", "Dansk film", [a, b]), folder("small", "Film", [c])]
        // The folder read three pages and the fourth did not answer: what it got is not the folder's answer,
        // and the page must not lose the shelf it already had.
        let failed = TheaterRules.landed(onThePage, in: ["big", "small"], read("big", "Dansk film", [], problem: "no route"))
        XCTAssertEqual(failed.first { $0.id == "big" }?.films.map(\.id), ["a", "b"])
        XCTAssertEqual(failed.map(\.id), ["big", "small"], "and the order is the page's")

        // A partial answer is kept out too: the films it did get do not replace the whole folder.
        let partial = TheaterRules.landed(onThePage, in: ["big", "small"], read("big", "Dansk film", [a], problem: "no route"))
        XCTAssertEqual(partial.first { $0.id == "big" }?.films.map(\.id), ["a", "b"])
    }

    func testTheFirstReadThatOnlyGotPartwayLandsWhatItGot() {
        let a = film("a", "A")
        let arrived = TheaterRules.landed([], in: ["big", "small"], read("big", "Dansk film", [a], problem: "no route"))
        XCTAssertEqual(arrived.map(\.id), ["big"], "a folder nobody has seen yet is better with what it has than with nothing")
        XCTAssertEqual(arrived[0].films.map(\.id), ["a"])
        XCTAssertEqual(arrived[0].title, "Dansk film")
    }

    func testAReadCancelledWithThePageKeepsTheFolderAsItWas() {
        let a = film("a", "A")
        let onThePage = [folder("big", "Dansk film", [a])]
        // The owner left the page mid-read: the films in flight are not an answer, and the title too stays.
        let cancelled = TheaterRules.landed(onThePage, in: ["big"], read("big", "Dansk film 2", [], cancelled: true))
        XCTAssertEqual(cancelled.map(\.id), ["big"])
        XCTAssertEqual(cancelled.first { $0.id == "big" }?.films.map(\.id), ["a"])
        XCTAssertEqual(cancelled.first { $0.id == "big" }?.title, "Dansk film", "a read that did not finish says nothing")
    }

    func testACancelledReadIsItsOwnFactAndNotAFailedOne() {
        // Both reads keep the shelf, and the old single flag could not tell them apart. The one that could not
        // be made has the line the owner reads; the one that stopped with the page has nothing to say
        // (TC-C071 fix2).
        let stopped = read("big", "Dansk film 2", [], cancelled: true)
        let broken = read("big", "Dansk film 2", [], problem: "no route")
        XCTAssertFalse(stopped.complete, "a read that stopped with the page answers for nothing")
        XCTAssertNil(stopped.problem, "…and there is nothing to tell the owner about it")
        XCTAssertFalse(broken.complete)
        XCTAssertEqual(broken.problem, "no route", "the read that could not be made is the one with a line")
        XCTAssertFalse(broken.cancelled)
    }

    func testAGoodReadThatFoundNothingEmptiesTheFolder() {
        let a = film("a", "A")
        let onThePage = [folder("big", "Dansk film", [a]), folder("small", "Film", [])]
        let emptied = TheaterRules.landed(onThePage, in: ["big", "small"], read("big", "Dansk film", []))
        XCTAssertTrue(emptied.first { $0.id == "big" }!.films.isEmpty, "the server said the folder is empty now")
        XCTAssertFalse(TheaterRules.shelves(all: [], resumed: [], folders: emptied, hero: nil).contains { $0.id == "big" },
                       "and the shelf of an empty folder is gone")
    }

    // MARK: The pills and the filter

    func testThePillsAreAllAndEveryFolderBiggestFirst() {
        let folders = [folder("big", "Dansk film", []), folder("small", "Film", [])]
        XCTAssertEqual(TheaterRules.choices(folders), [.all, .folder("big"), .folder("small")])
    }

    func testTheChosenFolderIsTheOnlyOneThePageShows() {
        let a = film("a", "A")
        let b = film("b", "B")
        let folders = [folder("big", "Dansk film", [a]), folder("small", "Film", [b])]
        let all = [a, b]
        XCTAssertEqual(TheaterRules.films(for: .all, in: folders, all: all, query: "").map(\.id), ["a", "b"])
        XCTAssertEqual(TheaterRules.films(for: .folder("small"), in: folders, all: all, query: "").map(\.id), ["b"])
        // A folder that is not there (still reading, or gone) shows nothing rather than the whole library.
        XCTAssertTrue(TheaterRules.films(for: .folder("gone"), in: folders, all: all, query: "").isEmpty)
    }

    func testTheSearchFiltersTitlesAndDropsAnEmptyShelf() {
        let dune = film("d", "Dune - Dansk subs")
        let arrival = film("a", "Arrival")
        let shelf = TheaterShelf(id: "f-1", title: "Film", films: [dune, arrival], showsAll: true)
        let shelves = [shelf, TheaterShelf(id: "other", title: "Anden", films: [arrival], showsAll: true)]

        XCTAssertEqual(TheaterRules.filtered(shelves, query: "  dune  ").map(\.id), ["f-1"],
                       "case and the spaces around the word are not part of it")
        XCTAssertEqual(TheaterRules.filtered(shelves, query: "dune").first?.films.map(\.id), ["d"])
        XCTAssertEqual(TheaterRules.filtered(shelves, query: "").count, 2, "no search, nothing filtered")
        XCTAssertTrue(TheaterRules.matches(dune, query: "   "))
    }

    func testTheSearchFiltersTheGridsFilmsAndNotOnlyTheShelves() {
        let dune = film("d", "Dune - Dansk subs")
        let arrival = film("a", "Arrival")
        let folders = [folder("big", "Dansk film", [dune, arrival]), folder("small", "Film", [arrival])]
        let all = [dune, arrival]
        // The grid is `films(for:)` alone: it has no `filtered` behind it, so this is the only place the
        // search of a chosen folder is pinned. Delete the filter there and the shelves still pass (fix2).
        XCTAssertEqual(TheaterRules.films(for: .folder("big"), in: folders, all: all, query: "dune").map(\.id), ["d"])
        XCTAssertEqual(TheaterRules.films(for: .folder("big"), in: folders, all: all, query: "  DUNE ").map(\.id), ["d"],
                       "the spaces around the word and its case are not part of it")
        XCTAssertTrue(TheaterRules.films(for: .folder("big"), in: folders, all: all, query: "nobody").isEmpty)
        XCTAssertEqual(TheaterRules.films(for: .all, in: folders, all: all, query: "arrival").map(\.id), ["a"],
                       "and the same word on the whole page")
    }

    // MARK: The lines under a title

    func testTheEditionComesAfterTheDash() {
        let up = TheaterRules.split("Up - Dansk dub + Dansk subs")
        XCTAssertEqual(up.name, "Up")
        XCTAssertEqual(up.edition, "Dansk dub + Dansk subs")
        XCTAssertEqual(TheaterRules.split("Blade Runner").name, "Blade Runner")
        XCTAssertEqual(TheaterRules.split("Blade Runner").edition, nil)
        // Only the first dash splits: a title with a second one keeps it in the edition, as the web does.
        let twice = TheaterRules.split("A - B - C")
        XCTAssertEqual(twice.name, "A")
        XCTAssertEqual(twice.edition, "B - C")
    }

    func testTheQuietLineIsWhatIsLeftOrTheLengthAndThenTheEdition() {
        // What is left *or* the length, never both: with a minute saved the owner does not need the running
        // time as well, and this is what the card has always shown.
        XCTAssertEqual(TheaterRules.detail(remaining: "42 min left", length: "1:30:00", edition: "Dansk subs"), "42 min left · Dansk subs")
        XCTAssertEqual(TheaterRules.detail(remaining: nil, length: "1:30:00", edition: "Dansk subs"), "1:30:00 · Dansk subs")
        XCTAssertEqual(TheaterRules.detail(remaining: nil, length: nil, edition: "Dansk subs"), "Dansk subs")
        XCTAssertEqual(TheaterRules.detail(remaining: nil, length: nil, edition: nil), "")
    }

    // MARK: One film and its editions, and the series it stands in (TC-C086)

    /// A file as a server that speaks the contract answers it: which film it is an edition of, and where that
    /// film stands in its series.
    private func edition(_ id: String, _ title: String, key: String, name: String, year: Int? = nil,
                         words: String? = nil, one: MediaSeries? = nil, added: String? = nil,
                         durationMs: Int? = 5_400_000) -> TheaterFilm {
        let ofFilm = MediaFilm(key: key, name: name, year: year, edition: words, series: one)
        return TheaterFilm(film: MediaItem(id: id, kind: "video", title: title, durationMs: durationMs, film: ofFilm),
                           addedAt: added.flatMap(GalleryFormat.parse))
    }

    func testTheFilesOfOneFilmAreOneCard() {
        let subs = edition("b", "Alien.1979.1080p - Dansk subs", key: "alien", name: "Alien", year: 1979, words: "Dansk subs")
        let dub = edition("a", "Alien.1979.2160p - Dansk dub", key: "alien", name: "Alien", year: 1979, words: "Dansk dub")
        let films = TheaterRules.movies(from: [dub, subs])
        XCTAssertEqual(films.count, 1, "the same film in two editions is still one film")
        XCTAssertEqual(films.first?.id, "alien", "the card is the film, and the server's key is what makes them one")
        XCTAssertEqual(films.first?.name, "Alien", "the film's own clean name, not a file's title")
        XCTAssertEqual(films.first?.editions.map(\.id), ["a", "b"], "every edition, in the order the files came")
        XCTAssertEqual(films.first?.playing.id, "b", "nothing watched yet: the edition the words say the owner can read")
        XCTAssertEqual(films.first?.year, 1979)
        XCTAssertNil(films.first?.place, "a film in no series has no place")
        XCTAssertTrue(films.first!.hasVersions, "two files, so the page has a *Version* to offer")
        XCTAssertFalse(TheaterRules.movies(from: [dub]).first!.hasVersions, "one file offers nothing to choose")
    }

    func testTheFileThatPlaysIsTheOneWatchedLastThenTheOneWithSubtitlesThenTheFirstByName() {
        let theatrical = edition("t", "Alien - Theatrical cut", key: "alien", name: "Alien", words: "Theatrical cut")
        let director = edition("d", "Alien - Directors cut", key: "alien", name: "Alien", words: "Directors cut")
        let subs = edition("s", "Alien - Dansk subs", key: "alien", name: "Alien", words: "Dansk subs")
        let all = [theatrical, director, subs]
        XCTAssertEqual(TheaterRules.playing(all, watched: ["d", "s"])?.id, "d", "what the owner played last wins them both")
        XCTAssertEqual(TheaterRules.playing(all, watched: [])?.id, "s", "else the edition the words say the owner can read")
        XCTAssertEqual(TheaterRules.playing([theatrical, director], watched: [])?.id, "d", "else the first by name")
        XCTAssertNil(TheaterRules.playing([], watched: []), "a film with no file is no film")
    }

    func testTheVersionMenuSpeaksTheEditionsOwnWords() {
        XCTAssertEqual(TheaterRules.editionWords(edition("a", "Up - Dansk dub + Dansk subs", key: "up", name: "Up")),
                       "Dansk dub + Dansk subs", "the title after the dash says it when the server gives no word")
        XCTAssertEqual(TheaterRules.editionWords(edition("a", "up.mkv", key: "up", name: "Up", words: "Criterion")),
                       "Criterion", "and the server's own word comes first")
        XCTAssertNil(TheaterRules.editionWords(edition("a", "up.mkv", key: "up", name: "Up")), "nothing says")
        XCTAssertTrue(TheaterRules.hasSubtitles(edition("a", "Op - Dansk undertekster", key: "op", name: "Op")))
        XCTAssertFalse(TheaterRules.hasSubtitles(edition("a", "Op - Dansk dub", key: "op", name: "Op")),
                       "a dub is not something the owner reads")
    }

    func testTheQuietLineUnderAFilmsNameIsTheYearAndTheLength() {
        XCTAssertEqual(TheaterRules.detail(year: 1979, remaining: nil, length: "1:57:00"), "1979 · 1:57:00")
        XCTAssertEqual(TheaterRules.detail(year: 1979, remaining: "42 min left", length: "1:57:00"), "1979 · 42 min left",
                       "what is left, or the length, never both")
        XCTAssertEqual(TheaterRules.detail(year: nil, remaining: nil, length: "1:57:00"), "1:57:00",
                       "a film the server gives no year for is not shown with a hole where it would be")
        XCTAssertEqual(TheaterRules.detail(year: nil, remaining: nil, length: nil), "")
    }

    func testASeriesShelfStandsAfterContinueAndRecentlyAddedAndBeforeTheFolders() throws {
        // Fourteen films so both built-in shelves are on, three of them Harry Potter with their places given
        // backwards: the shelf has to put them right, and hold its place in the page's order.
        let dated = (1...14).map { n -> TheaterFilm in
            var place: Int?
            if n <= 3 { place = 4 - n }
            return edition("f\(n)", "Film \(n)", key: "k\(n)", name: "Film \(n)",
                           one: place.map { MediaSeries(id: "hp", name: "Harry Potter", order: $0) },
                           added: "2026-01-\(String(format: "%02d", n))T10:00:00Z")
        }
        let shelves = TheaterRules.shelves(all: dated, resumed: [dated[9]], folders: [folder("f-1", "Film", dated)],
                                           hero: dated[0])
        XCTAssertEqual(shelves.map(\.id), [TheaterShelf.continueID, TheaterShelf.recentID, "hp", "f-1"],
                       "continue watching, recently added, the series, then the folders")
        let shelf = try XCTUnwrap(shelves.first { $0.id == "hp" })
        XCTAssertEqual(shelf.title, "Harry Potter")
        XCTAssertTrue(shelf.verbatim, "the server's name is never looked up in the app's catalog")
        XCTAssertTrue(shelf.showsAll, "*See all* opens the series")
        XCTAssertEqual(shelf.opens, TheaterChoice.series("hp"), "and not the folder that happens to be called that")
        XCTAssertEqual(shelf.films.map(\.id), ["k3", "k2", "k1"], "the films in their place in it")
    }

    func testASeriesOfOneFilmIsStillAShelf() {
        let lone = edition("n", "nobody.mkv", key: "nobody", name: "Nobody", one: MediaSeries(id: "one", name: "Only one"))
        let free = film("a", "Arrival")
        XCTAssertEqual(TheaterRules.series(of: TheaterRules.movies(from: [lone, free]), listed: []).map(\.id), ["one"],
                       "one film is still a series, and a film outside every series makes none")
        let shelves = TheaterRules.shelves(all: [lone, free], resumed: [],
                                           folders: [folder("f-1", "Film", [lone, free])], hero: nil)
        XCTAssertEqual(shelves.map(\.id), ["one", "f-1"])
        XCTAssertEqual(shelves.first?.films.map(\.id), ["nobody"])
    }

    func testASeriesStandsByItsPlaceThenItsYearThenItsName() {
        func inIt(_ id: String, _ name: String, place: Int? = nil, year: Int? = nil) -> TheaterFilm {
            edition(id, "\(name).mkv", key: id, name: name, year: year,
                    one: place.map { MediaSeries(id: "hp", name: "Harry Potter", order: $0) })
        }
        // The list comes in backwards, and the two films the server says nothing about come in the wrong name
        // order too: what shows is the place, then the year, then the name. The rule orders films, so the files
        // are grouped into films first, as the page does.
        let shown = TheaterRules.inOrder(TheaterRules.movies(from: [inIt("last", "Tales"), inIt("newer", "Quidditch", year: 1990),
                                                                   inIt("two", "Chamber", place: 2), inIt("older", "Beedle", year: 1980),
                                                                   inIt("one", "Philosopher", place: 1), inIt("amulet", "Amulet")]))
        XCTAssertEqual(shown.map(\.id), ["one", "two", "older", "newer", "amulet", "last"],
                       "the place the server gave, then the year, then the name")
    }

    func testTheSeriesKeepTheOrderOfTheServersTableAndTheOnesItMissesFollowByName() {
        func ofOne(_ id: String, _ name: String) -> TheaterFilm {
            edition(id, "\(id).mkv", key: id, name: name, one: MediaSeries(id: id, name: name))
        }
        let films = TheaterRules.movies(from: [ofOne("marvel", "MCU"), ofOne("disney", "Disney"), ofOne("hp", "Harry Potter")])
        XCTAssertEqual(TheaterRules.series(of: films, listed: ["hp", "disney"]).map(\.id), ["hp", "disney", "marvel"],
                       "the table's order first, and a series the table never named after them by name")
        XCTAssertEqual(TheaterRules.series(of: films, listed: []).map(\.id), ["disney", "hp", "marvel"],
                       "an older server names no order at all, so the names give it")
    }

    func testThePillsAreAllThenTheSeriesThenTheFolders() {
        let folders = [folder("big", "Dansk film", []), folder("small", "Film", [])]
        let ones = [MediaSeries(id: "hp", name: "Harry Potter"), MediaSeries(id: "dc", name: "DC")]
        XCTAssertEqual(TheaterRules.choices(folders, series: ones),
                       [.all, .series("hp"), .series("dc"), .folder("big"), .folder("small")])
    }

    func testAChosenSeriesShowsItsFilmsInTheirPlaceAndNumbered() {
        let two = edition("b", "chamber.mkv", key: "k2", name: "Chamber",
                          one: MediaSeries(id: "hp", name: "Harry Potter", order: 2))
        let one = edition("a", "philosopher.mkv", key: "k1", name: "Philosopher",
                          one: MediaSeries(id: "hp", name: "Harry Potter", order: 1))
        let free = film("z", "Arrival")
        let shown = TheaterRules.films(for: .series("hp"), in: [], all: [two, one, free], query: "")
        XCTAssertEqual(shown.map(\.id), ["k1", "k2"], "in their place in it, and nothing from outside it")
        XCTAssertEqual(shown.compactMap(\.place), [1, 2], "the page numbers them where the server knows the place")
        XCTAssertNil(TheaterRules.movies(from: [free]).first?.series, "and a file the server says nothing about is in none")
    }

    func testTheSearchFindsAFilmOnceByItsCleanNameItsSeriesAndItsFilesTitle() throws {
        let poke = MediaSeries(id: "poke", name: "Pokemon")
        let subs = edition("s", "pokemon.1998.mkv - Dansk subs", key: "mew", name: "Mewtwo Strikes Back",
                           words: "Dansk subs", one: poke)
        let dub = edition("d", "pokemon.1998.mkv - Dansk dub", key: "mew", name: "Mewtwo Strikes Back",
                          words: "Dansk dub", one: poke)
        let movies = TheaterRules.movies(from: [subs, dub])
        let one = try XCTUnwrap(movies.first)
        XCTAssertTrue(TheaterRules.matches(one, query: "mewtwo"), "the clean name")
        XCTAssertTrue(TheaterRules.matches(one, query: " POKEMON "), "the series' name, spaces and case aside")
        XCTAssertTrue(TheaterRules.matches(one, query: "dansk dub"), "one file's own title")
        XCTAssertFalse(TheaterRules.matches(one, query: "pikachu"))
        XCTAssertEqual(TheaterRules.films(for: .all, in: [], all: [subs, dub], query: "1998").map(\.id), ["mew"],
                       "both files say the year, and the film is found once")
    }

    func testAServerThatSaysNothingAboutFilmsIsShownAsItAlwaysWas() {
        let dune = film("d", "Dune - Dansk subs")
        let arrival = film("a", "Arrival")
        let films = TheaterRules.movies(from: [dune, arrival])
        XCTAssertEqual(films.map(\.id), ["d", "a"], "one card per file, in the order the files came")
        XCTAssertEqual(films.map(\.name), ["Dune", "Arrival"], "the file's own title, its edition cut off as before")
        XCTAssertNil(films.first?.film, "nothing to show the year from, so the card keeps the line it always had")
        XCTAssertEqual(films.map(\.playing.id), ["d", "a"], "the file is its own")
        XCTAssertFalse(films.first!.hasVersions)
        XCTAssertTrue(TheaterRules.series(of: films, listed: []).isEmpty, "and no series to shelf")
        XCTAssertEqual(TheaterRules.hero(all: [dune, arrival], resumed: [arrival])?.id, "a")
    }

    func testAnItemCarriesWhatTheServerSaysAboutItsFilmAndNoneWhereItSaysNothing() throws {
        let item = try Fixtures.decode(MediaItem.self, """
        {"id":"1","kind":"video","title":"pokemon.1998.mkv",
         "film":{"key":"mew","name":"Mewtwo Strikes Back","year":1998,"edition":"Dansk subs",
                 "series":{"id":"poke","name":"Pokemon","order":3}}}
        """)
        XCTAssertEqual(item.film, MediaFilm(key: "mew", name: "Mewtwo Strikes Back", year: 1998, edition: "Dansk subs",
                                            series: MediaSeries(id: "poke", name: "Pokemon", order: 3)))

        let plain = try Fixtures.decode(MediaItem.self, """
        {"id":"2","kind":"video","title":"arrival.mkv",
         "film":{"key":"a","name":"Arrival","year":null,"edition":null,"series":null}}
        """)
        XCTAssertEqual(plain.film, MediaFilm(key: "a", name: "Arrival", year: nil, edition: nil, series: nil))

        let old = try Fixtures.decode(MediaItem.self, #"{"id":"3","kind":"video","title":"arrival.mkv"}"#)
        XCTAssertNil(old.film, "a server before the contract sends no film, and the item reads that as nothing")
    }

    func testTheSeriesRowsCarryTheirNameAndNoneOfWhatThePageCounts() throws {
        let rows = try Fixtures.decode([MediaSeries].self, """
        [{"id":"hp","name":"Harry Potter","films":8,"items":21},{"id":"dc","name":"DC","films":2,"items":2}]
        """)
        XCTAssertEqual(rows, [MediaSeries(id: "hp", name: "Harry Potter"), MediaSeries(id: "dc", name: "DC")],
                       "a row of the table says no place, and what it counts is the page's own business")
    }

    // MARK: The layout (TC-C093)

    func testEveryWidthComesFromThePageAndLeavesTheNextFilmInSight() {
        for page in [320, 375, 393, 430] as [CGFloat] {
            let sizes = TheaterSizes(page: page)
            XCTAssertEqual(sizes.hero, page - 2 * LucinaTokens.Space.gutter)
            // One film to go on with and the start of the next; two small ones and the start of a third.
            XCTAssertLessThan(sizes.large + LucinaTokens.Space.gridGap, sizes.inner)
            XCTAssertLessThan(2 * sizes.small + 2 * LucinaTokens.Space.gridGap, page - LucinaTokens.Space.gutter)
            XCTAssertEqual(sizes.columns, 1)
            XCTAssertLessThan(sizes.row, sizes.inner / 2)
        }
        let wide = TheaterSizes(page: 820)
        XCTAssertEqual(wide.columns, 2)
        XCTAssertLessThanOrEqual(2 * wide.column + LucinaTokens.Space.lg, wide.inner)
        XCTAssertLessThanOrEqual(wide.hero, 560)
        // A page that has not been measured yet asks for nothing below zero.
        XCTAssertEqual(TheaterSizes(page: 0).hero, 0)
    }

    /// The fault this layout is for: a poster of another shape made its card bigger than it was told to be.
    func testAPosterOfAnyShapeNeverMakesItsBoxBigger() {
        let posters: [CGSize] = [CGSize(width: 1600, height: 1200), CGSize(width: 2390, height: 1000), CGSize(width: 600, height: 900)]
        for width in [141, 165, 259, 361] as [CGFloat] {
            for poster in posters {
                let box = UIHostingController(rootView: FilmBox(width: width) {
                    Color.red.frame(width: poster.width, height: poster.height)
                })
                let size = box.sizeThatFits(in: CGSize(width: 4000, height: 4000))
                XCTAssertEqual(size.width, width, accuracy: 0.5)
                XCTAssertEqual(size.height, TheaterSizes.height(width), accuracy: 0.5)
            }
        }
    }

    func testALengthIsSaidInHoursAndMinutes() {
        XCTAssertEqual(TheaterRules.span(7_860), String(localized: "\(2) h \(11) min"))
        XCTAssertEqual(TheaterRules.span(7_200), String(localized: "\(2) h"))
        XCTAssertEqual(TheaterRules.span(2_640), String(localized: "\(44) min"))
        // Seconds from the end is still a minute, and an hour less a second is an hour.
        XCTAssertEqual(TheaterRules.span(5), String(localized: "\(1) min"))
        XCTAssertEqual(TheaterRules.span(3_599), String(localized: "\(1) h"))
        XCTAssertNil(TheaterRules.span(0))
        XCTAssertNil(TheaterRules.span(.infinity))
    }

    func testOnlyASeriesShelfIsATile() {
        XCTAssertTrue(TheaterShelf(id: "s", title: "S", films: [] as [TheaterMovie], showsAll: true, opens: .series("s")).isSeries)
        XCTAssertFalse(TheaterShelf(id: "f", title: "F", films: [] as [TheaterMovie], showsAll: true, opens: .folder("f")).isSeries)
        XCTAssertFalse(TheaterShelf(id: TheaterShelf.continueID, title: "C", films: [] as [TheaterMovie], showsAll: false).isSeries)
    }

    func testEpisodesAreCountedAsEpisodes() {
        func movie(_ name: String, place: Int?) -> TheaterMovie {
            let file = film(name, name)
            return TheaterMovie(key: name, name: name,
                                film: MediaFilm(key: name, name: name, year: nil, edition: nil,
                                                series: MediaSeries(id: "s", name: "S", order: place)),
                                editions: [file], playing: file)
        }
        XCTAssertTrue(TheaterRules.isShow([movie("Episode 1", place: 1), movie("Episode 2", place: 2)]))
        XCTAssertFalse(TheaterRules.isShow([movie("Episode 1", place: 1), movie("Up", place: 2)]))
        XCTAssertFalse(TheaterRules.isShow([movie("Pokémon Heroes", place: 5)]))
        XCTAssertFalse(TheaterRules.isShow([]))
    }
}
