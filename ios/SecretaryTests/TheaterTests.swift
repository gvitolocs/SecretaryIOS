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
}
