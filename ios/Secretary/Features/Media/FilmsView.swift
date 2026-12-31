import SwiftUI

/// Theater (owner, 2026-10-26): the film folders on the server (`scope=films`, the "Film" and "Dansk
/// film" folders), apart from the Gallery (phone backups) and the Drive (the archive). Continue
/// watching comes first; a tap plays from the saved minute.
///
/// The look of 2026-12 (TC-C071): the film to go on with opens the page as a hero, a row of pills under
/// the title bar filters it, and what follows is shelves — *Continue watching*, *Recently added*, one per
/// folder — or a grid when a pill names a folder. The folders are read at the same time and each shows
/// when it arrives, in the order of size. The television button is on every card, on the hero and in the
/// player, so *Play on TV* is never missing. The rules of the page are `TheaterRules`, the card is
/// `FilmCard`, the opener is `TheaterHero`; what is left here is the page and its reading.
struct FilmsView: View {
    @Environment(MediaPlayer.self) private var media
    @Environment(GalleryStore.self) private var gallery
    @Environment(AppModel.self) private var app
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// The folders that have arrived, in the fixed order: biggest first.
    @State private var folders: [TheaterFolder] = []
    /// The order the server counted them in, so a folder that arrives late takes its place in it instead
    /// of pushing the ones already on the page down.
    @State private var order: [String] = []
    @State private var query = ""
    /// The page reads from the first frame, so the placeholders and the strip's place are there from it too
    /// and nothing moves when the folders arrive.
    @State private var loading = true
    @State private var loadError: String?
    /// The read of the folders in flight, or nil. The page reads once and whoever asks during it waits for
    /// that read: a pull-to-refresh mid-read started a second read of its own, and a folder could then show
    /// the films of whichever of the two finished last (TC-C071 fix2).
    @State private var reading: Task<Void, Never>?
    /// What the page works out from the films it has, kept from the change that made it rather than worked
    /// out again in every pass of the body: every film once (the library), the folder each sits in, the
    /// films newest first, and the films the player says are started. A pass happens for a keystroke in the
    /// search and for a tick of the mini player, and a card used to ask its own folder by rebuilding the
    /// whole map (TC-C071 fix2).
    @State private var library: [TheaterFilm] = []
    @State private var albums: [String: String] = [:]
    @State private var newest: [TheaterFilm] = []
    @State private var started: [TheaterFilm] = []

    /// Where the page begins: a chosen pill brings the owner back to the top of it.
    private static let topID = "theater-top"
    /// The most films read out of one folder, as before. Nonisolated: a folder's pages are read in a task of
    /// its own, off the main actor, and that task is what counts them.
    private nonisolated static let pageLimit = 2000
    /// The hero's height as a share of the page.
    private static let heroShare: CGFloat = 0.46
    /// …and its ceiling, so a tall screen does not turn the opener into a banner the films have to scroll
    /// past. It is a clamp on the share, not a second rule.
    private static let heroMax: CGFloat = 440

    var body: some View {
        @Bindable var media = media
        let shown = TheaterRules.films(for: choice, in: folders, all: library, query: query)
        let hero = heroFilm(in: shown)
        let pages = choice == .all ? shelves(hero: hero) : []

        GeometryReader { page in
            ScrollViewReader { edge in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: LucinaTokens.Space.lg) {
                        if let loadError {
                            Text(loadError).font(LucinaTokens.Fonts.footnote).foregroundStyle(Theme.textSecondary)
                                .padding(.horizontal, LucinaTokens.Space.gutter)
                        }
                        if let hero {
                            TheaterHero(film: hero, album: albums[hero.id], height: heroHeight(page)) { fromStart in
                                play(hero, fromStart: fromStart)
                            }
                        }
                        ForEach(pages) { shelf in
                            TheaterShelfRow(shelf: shelf, albums: albums,
                                            play: { film, fromStart in play(film, fromStart: fromStart) }) { id in
                                select(.folder(id), edge: edge)
                            }
                        }
                        if case let .folder(id) = choice {
                            TheaterGrid(films: shown, album: id) { film, fromStart in
                                play(film, fromStart: fromStart)
                            }
                            .padding(.horizontal, LucinaTokens.Space.gutter)
                        }
                        // Where the films will be while the folders read, so nothing jumps when they land.
                        if loading && folders.isEmpty {
                            TheaterPlaceholders().padding(.horizontal, LucinaTokens.Space.gutter)
                        }
                        if folders.isEmpty, !loading, loadError == nil {
                            ContentUnavailableView("Nothing in the Theater yet", systemImage: "film",
                                                   description: Text("The Theater shows the films in the Film and Dansk film folders on the server."))
                        }
                    }
                    .padding(.bottom, LucinaTokens.Space.xxl)
                    .id(Self.topID)
                }
                // The hero's own picture, blurred and dark, behind the page's top — under the pills, and
                // under the page's colour, which `lucinaScreen` puts in behind this.
                .background(alignment: .top) {
                    if let hero {
                        TheaterHeroBackdrop(film: hero, size: CGSize(width: page.size.width,
                                                                     height: heroHeight(page) + LucinaTokens.Space.xxxl))
                            .frame(maxHeight: .infinity, alignment: .top)
                    }
                }
                .lucinaScreen("Theater")
                .safeAreaInset(edge: .top, spacing: 0) {
                    // Mounted from the first frame, showing only the *All* pill while the folders are on their
                    // way: the strip's place is part of the page, so the top inset does not grow by its 60
                    // points the moment the first folder lands and push the page down (TC-C071 fix2).
                    if loading || !folders.isEmpty {
                        TheaterPills(folders: folders, chosen: choice) { select($0, edge: edge) }
                    }
                }
                .searchable(text: $query, prompt: Text("Search films"))
                .safeAreaInset(edge: .bottom, spacing: 0) {
                    if media.current != nil, !media.presented { MiniPlayer() }
                }
                .task {
                    await load()
                    playRequested()
                    #if DEBUG || SCREENSHOTS
                    // Not cancelled when the player cover hides this screen.
                    Task { @MainActor in
                        await MediaSelfTest.runIfRequested(media: media, items: library.map(\.film))
                        await MediaSelfTest.timeToFirstFrame(media: media, items: library.map(\.film))
                    }
                    #endif
                }
                .task { await media.syncProgress() }
                .onChange(of: media.progressRevision) { _, _ in remapStarted() }
                .onChange(of: app.openFilmID) { _, _ in playRequested() }
                .refreshable {
                    await load()
                    await media.syncProgress()
                }
                .fullScreenCover(isPresented: $media.presented) { MediaPlayerScreen() }
            }
        }
        // A cinema is dark whatever the room is: the Theater sets its colour scheme once, here, and the
        // navigation bar, the pills, the hero, the cards and the placeholders all read dark with it.
        // Doing it colour by colour is what left the television button white on white and the pills dark on
        // dark in the light appearance (TC-C071 review B3, B4).
        .preferredColorScheme(.dark)
    }

    // MARK: What the page shows

    /// The films of the folders, once each, in the order the page shows them.
    private static func films(of folders: [TheaterFolder]) -> [TheaterFilm] {
        var seen = Set<String>()
        return folders.flatMap(\.films).filter { seen.insert($0.id).inserted }
    }

    /// The library, the folder of each film, and the newest order — kept as the folders change, not worked
    /// out per card or per pass. A card in a shelf of more than one folder needs its folder for a screen
    /// asked to keep to that album, and a row of thirty cards that each rebuilt the map made the page cost
    /// the whole library thirty times over (TC-C071 fix2).
    private func remap(_ arrived: [TheaterFolder]) {
        let films = Self.films(of: arrived)
        var map: [String: String] = [:]
        map.reserveCapacity(films.count)
        for folder in arrived {
            for film in folder.films where map[film.id] == nil { map[film.id] = folder.id }
        }
        library = films
        albums = map
        newest = TheaterRules.newestFirst(films)
        remapStarted()
    }

    /// The films the player says are started and unfinished, in its order. Their own step because they are
    /// the part the player changes: a saved minute lands without the library moving.
    private func remapStarted() {
        started = TheaterRules.resumed(all: library, recentIDs: media.continueItems(in: library.map(\.film)).map(\.id))
    }

    /// The chosen pill: kept while the app is open. A folder still reading is the choice too — a page that
    /// is not read yet shows its placeholders rather than the whole library.
    private var choice: TheaterChoice {
        guard let id = app.theaterFolderID else { return .all }
        if loading || folders.contains(where: { $0.id == id }) { return .folder(id) }
        return .all
    }

    /// The shelves of the *All* page, with the search on them.
    private func shelves(hero: TheaterFilm?) -> [TheaterShelf] {
        TheaterRules.filtered(TheaterRules.shelves(all: library, resumed: started, folders: folders, hero: hero,
                                                   newest: newest),
                              query: query)
    }

    /// The film the page opens with, out of what the page shows. A search is the owner looking for
    /// something, so the results carry it and the hero stands aside (as *Continue watching* did).
    private func heroFilm(in films: [TheaterFilm]) -> TheaterFilm? {
        guard query.trimmingCharacters(in: .whitespaces).isEmpty, !films.isEmpty else { return nil }
        // The films to go on with are the whole library's, in the player's order; a folder's page takes the
        // first of them that it shows. What the page shows is a part of the library, so the same count means
        // the same films and nothing is filtered.
        var resumed = started
        if films.count != library.count {
            let here = Set(films.map(\.id))
            resumed = started.filter { here.contains($0.id) }
        }
        return TheaterRules.hero(all: films, resumed: resumed)
    }

    /// The hero's height: the page's share of itself, between 200 points and one screen's worth.
    /// `page.size.height` alone, with no safe-area terms: the large title collapsing, the mini player
    /// appearing and the search keyboard are all changes to the safe area, and a height read from them
    /// resized the hero and moved the page under it mid-read (TC-C071 fix2).
    private func heroHeight(_ page: GeometryProxy) -> CGFloat {
        min(Self.heroMax, max(200, page.size.height * Self.heroShare))
    }

    private func select(_ pick: TheaterChoice, edge: ScrollViewProxy) {
        guard pick != choice else { return }
        switch pick {
        case .all: app.theaterFolderID = nil
        case let .folder(id): app.theaterFolderID = id
        }
        withAnimation(reduceMotion ? nil : .easeInOut(duration: LucinaTokens.Motion.slow)) {
            edge.scrollTo(Self.topID, anchor: .top)
        }
    }

    // MARK: Playing

    /// The film a `/films/play/<id>` link asked for, once the folders are loaded.
    private func playRequested() {
        guard let id = app.openFilmID, !loading else { return }
        app.openFilmID = nil
        if let film = library.first(where: { $0.id == id }) { play(film, fromStart: false) }
    }

    /// One film at a time: the next file in a folder is another film, not a next episode.
    private func play(_ film: TheaterFilm, fromStart: Bool) {
        media.play([film.film], startAt: 0, fromStart: fromStart,
                   cast: CastSource(scope: .films, album: albums[film.id]))
        media.presented = true
    }

    // MARK: Reading

    /// One folder's read, from a task of its own: the films as the server gave them, the line the owner
    /// hears when it could not be made, and whether it stopped because the page went away.
    private struct FolderRead: Sendable {
        let id: String
        let title: String
        let items: [GalleryItem]
        let problem: String?
        let cancelled: Bool
    }

    /// The folders at the same time, each shown when it arrives — one read at a time. Whoever asks while one
    /// is going on waits for that read rather than starting another, and the wait gives the read its
    /// cancellation: the page going away, or a refresh let go of, is what stops the folder tasks
    /// (`TheaterRules.landed` keeps the shelves a stopped read did not answer for).
    private func load() async {
        loading = true
        if let read = reading {
            await Self.wait(read)
            return
        }
        let read = Task { @MainActor in await self.readFolders() }
        reading = read
        await Self.wait(read)
        if reading == read { reading = nil }
    }

    /// Awaits a read of the folders, and cancels it if the one waiting is itself cancelled. `Task.value` on
    /// its own would leave a read running that nobody is watching any more.
    private static func wait(_ read: Task<Void, Never>) async {
        await withTaskCancellationHandler {
            await read.value
        } onCancel: {
            read.cancel()
        }
    }

    /// The read itself: every album at once, each shown when it arrives. Every album reads its own pages, so
    /// the biggest one no longer waits for the slowest, and each answer lands in the fixed order rather than
    /// in the order it came. A folder that could not be read keeps the films already on the page: a failed
    /// refresh costs the page a line about the read, never a shelf (`TheaterRules.landed`).
    private func readFolders() async {
        defer { loading = false }
        do {
            let api = gallery.api()
            let albums = TheaterRules.ordered(try await api.albums(scope: "films"))
            order = albums.map(\.id)
            var arrived = folders
            var problem: String?
            await withTaskGroup(of: FolderRead.self) { group in
                for album in albums {
                    group.addTask {
                        var items: [GalleryItem] = []
                        var cursor: String?
                        repeat {
                            do {
                                let page = try await api.items(GalleryAPI.Filter(scope: "films", kind: "video", album: album.id),
                                                               cursor: cursor)
                                items += page.items
                                cursor = page.nextCursor
                            } catch is CancellationError {
                                return FolderRead(id: album.id, title: album.title, items: items, problem: nil, cancelled: true)
                            } catch {
                                return FolderRead(id: album.id, title: album.title, items: items,
                                                   problem: error.localizedDescription, cancelled: Task.isCancelled)
                            }
                        } while cursor != nil && items.count < Self.pageLimit && !Task.isCancelled
                        return FolderRead(id: album.id, title: album.title, items: items, problem: nil,
                                          cancelled: Task.isCancelled)
                    }
                }
                for await read in group {
                    if let problemText = read.problem { problem = problemText }
                    let films = films(of: read.items)
                    arrived = TheaterRules.landed(arrived, in: order,
                                                  TheaterRead(id: read.id, title: read.title, films: films,
                                                            problem: read.problem, cancelled: read.cancelled))
                    folders = arrived
                    remap(arrived)
                }
            }
            loadError = problem
            guard !Task.isCancelled else { return }
            let left = Set(order)
            let kept = TheaterRules.arranged(arrived.filter { left.contains($0.id) }, in: order)
            folders = kept
            remap(kept)
        } catch is CancellationError {
        } catch {
            loadError = error.localizedDescription
        }
    }

    /// The folder's films as the page keeps them: the library's date beside each, and the title order the
    /// shelves and the grid show.
    private func films(of items: [GalleryItem]) -> [TheaterFilm] {
        var seen = Set<String>()
        var films = items.compactMap { item -> TheaterFilm? in
            guard seen.insert(item.id).inserted else { return nil }
            return TheaterFilm(film: item.mediaItem, addedAt: item.createdAt.flatMap(GalleryFormat.parse))
        }
        films.sort { $0.film.title.localizedStandardCompare($1.film.title) == .orderedAscending }
        return films
    }
}

/// The filter under the title bar (TC-C071): `All`, then one pill per film folder as the server names it,
/// biggest first. A pill filters the page; the choice is kept while the app is open, so the page comes
/// back the way the owner left it. Glass because it is a control, accent because it is what is chosen.
private struct TheaterPills: View {
    let folders: [TheaterFolder]
    let chosen: TheaterChoice
    let select: (TheaterChoice) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: LucinaTokens.Space.xs) {
                ForEach(TheaterRules.choices(folders), id: \.self) { pick in
                    Button { select(pick) } label: {
                        label(pick)
                            // The pill stays 28 and the finger still gets its 44.
                            .padding(.vertical, (LucinaTokens.Space.tap - LucinaTokens.Space.xxl) / 2)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(pick == chosen ? .isSelected : [])
                    .accessibilityIdentifier(identifier(pick))
                }
            }
            .padding(.horizontal, LucinaTokens.Space.gutter)
            .padding(.vertical, LucinaTokens.Space.xs)
        }
        .accessibilityIdentifier("theaterPills")
    }

    /// The chosen pill carries the accent, the only one on the strip; the rest is glass over the page's
    /// picture. Both are a control's shape, so both are the same height, and both are 44 across: a folder
    /// named *A* is still a finger's target and not a 20-point dot (TC-C071 fix2).
    @ViewBuilder private func label(_ pick: TheaterChoice) -> some View {
        let pill = caption(pick)
            .font(LucinaTokens.Fonts.footnote.weight(.medium))
            .foregroundStyle(pick == chosen ? Theme.onAccent : Theme.text)
            .lineLimit(1)
            .padding(.horizontal, LucinaTokens.Space.md)
            .frame(minWidth: LucinaTokens.Space.tap)
            .frame(height: LucinaTokens.Space.xxl)
        if pick == chosen {
            pill.background(Theme.accentFill, in: Capsule())
        } else {
            pill.theaterGlass(cornerRadius: LucinaTokens.Space.xxl / 2)
        }
    }

    private func caption(_ pick: TheaterChoice) -> Text {
        switch pick {
        case .all: return Text("All")
        // The folder's own name as the server gives it: these titles are nobody's translation key, and the
        // catalog is full of words like *Resume* and *Search films* (TC-C071 fix2).
        case let .folder(id): return Text(verbatim: folders.first { $0.id == id }?.title ?? "")
        }
    }

    private func identifier(_ pick: TheaterChoice) -> String {
        switch pick {
        case .all: return "pill-all"
        case let .folder(id): return "pill-\(id)"
        }
    }
}
