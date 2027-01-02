import SwiftUI

// The Theater's shelves, its series and its lists (TC-C093). A shelf is a row of lying cards of one width,
// lined up at the top; a series is one tile; a folder's and a series' page is a list with one film per row.
// Every picture is a `FilmPicture` and every width comes from `TheaterSizes`.

/// One shelf: its header, and a row of cards that stops at a card.
struct TheaterShelfRow: View {
    let shelf: TheaterShelf
    let albums: [String: String]
    let sizes: TheaterSizes
    /// A press of a card: the film, the edition to play (nil for the one that plays), and whether from the
    /// beginning.
    let play: (TheaterMovie, TheaterFilm?, Bool) -> Void
    let seeAll: (TheaterShelf) -> Void

    private var continues: Bool { shelf.id == TheaterShelf.continueID }

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) {
            header
                .padding(.horizontal, LucinaTokens.Space.gutter)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(alignment: .top, spacing: LucinaTokens.Space.gridGap) {
                    ForEach(shelf.films) { movie in
                        FilmCard(movie: movie, album: albums[movie.playing.id],
                                 width: continues ? sizes.large : sizes.small,
                                 showsRemaining: continues) { edition, fromStart in
                            play(movie, edition, fromStart)
                        }
                    }
                }
                .scrollTargetLayout()
            }
            .contentMargins(.horizontal, LucinaTokens.Space.gutter, for: .scrollContent)
            .scrollTargetBehavior(.viewAligned)
        }
    }

    /// The shelf's own words are a catalog key; a folder's or a series' name is what the server wrote
    /// (TC-C071 fix2).
    @ViewBuilder private var header: some View {
        if shelf.verbatim {
            SectionHeader(verbatim: shelf.title) { counts }
        } else {
            SectionHeader(LocalizedStringKey(shelf.title)) { counts }
        }
    }

    @ViewBuilder private var counts: some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            Text("\(shelf.films.count)")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
            if shelf.showsAll { SeeAllButton { seeAll(shelf) } }
        }
    }
}

/// The series of the page, one tile each (TC-C093): its first film's picture, its name on a dark band, and
/// how many films or episodes it holds. A press opens the series.
struct TheaterSeriesRow: View {
    /// The series' shelves, as the rules order them.
    let shelves: [TheaterShelf]
    let sizes: TheaterSizes
    let open: (TheaterShelf) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) {
            SectionHeader("Series") {
                Text("\(shelves.count)")
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(Theme.textSecondary)
            }
            .padding(.horizontal, LucinaTokens.Space.gutter)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(alignment: .top, spacing: LucinaTokens.Space.gridGap) {
                    ForEach(shelves) { shelf in
                        tile(shelf)
                    }
                }
                .scrollTargetLayout()
            }
            .contentMargins(.horizontal, LucinaTokens.Space.gutter, for: .scrollContent)
            .scrollTargetBehavior(.viewAligned)
        }
        .accessibilityIdentifier("theaterSeries")
    }

    @ViewBuilder private func tile(_ shelf: TheaterShelf) -> some View {
        if let first = shelf.films.first {
            Button { open(shelf) } label: {
                VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                    FilmPicture(film: first.playing.film, width: sizes.small)
                        .overlay(alignment: .bottomLeading) { band(shelf.title) }
                        .clipShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.tile, style: .continuous))
                    TheaterSeriesCount(films: shelf.films)
                        .font(LucinaTokens.Fonts.caption2)
                        .foregroundStyle(Theme.textSecondary)
                        .lineLimit(1, reservesSpace: true)
                }
                .frame(width: sizes.small, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("series-\(shelf.id)")
        }
    }

    /// The name as the server wrote it, on a band dark enough for white whatever the picture is.
    private func band(_ name: String) -> some View {
        Text(verbatim: name)
            .font(LucinaTokens.Fonts.footnote.weight(.semibold))
            .foregroundStyle(.white)
            .lineLimit(1)
            .padding(.horizontal, LucinaTokens.Space.sm)
            .padding(.vertical, LucinaTokens.Space.xs)
            .frame(width: sizes.small, alignment: .leading)
            .background(.black.opacity(0.72))
    }
}

/// "5 films", or "26 episodes" where the films are a show's.
struct TheaterSeriesCount: View {
    let films: [TheaterMovie]

    var body: some View {
        if TheaterRules.isShow(films) {
            Text("\(films.count) episodes")
        } else {
            Text("\(films.count) films")
        }
    }
}

/// *See all*: its own pill rather than a chevron, because the title is not the button — a folder's name is
/// not an action, and a tap on it used to be lost.
struct SeeAllButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: LucinaTokens.Space.xs) {
                Text("See all")
                Image(systemName: "chevron.right").font(LucinaTokens.Fonts.caption2.weight(.semibold)).accessibilityHidden(true)
            }
            .font(LucinaTokens.Fonts.footnote.weight(.medium))
            .foregroundStyle(Theme.text)
            .padding(.horizontal, LucinaTokens.Space.sm)
            .frame(height: LucinaTokens.Space.xxl)
            .theaterGlass(cornerRadius: LucinaTokens.Radius.field)
            // The pill stays a pill, the finger gets its 44.
            .padding(.vertical, (LucinaTokens.Space.tap - LucinaTokens.Space.xxl) / 2)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        // The shelf's title is the heading; this sits in the same container and is a control, not a heading
        // for VoiceOver (TC-C071 fix2).
        .accessibilityRemoveTraits(.isHeader)
        .accessibilityIdentifier("seeAll")
    }
}

/// A folder's or a series' page: one film per row, and two beside each other where the page has room.
struct TheaterList: View {
    let films: [TheaterMovie]
    let album: String?
    let sizes: TheaterSizes
    /// A series' page shows each film's place in it.
    var showsPlace = false
    let play: (TheaterMovie, TheaterFilm?, Bool) -> Void

    var body: some View {
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: LucinaTokens.Space.lg), count: sizes.columns),
                  alignment: .leading, spacing: LucinaTokens.Space.md) {
            ForEach(films) { movie in
                FilmCard(movie: movie, album: album, width: sizes.row, style: .row, showsRemaining: true,
                         showsPlace: showsPlace) { edition, fromStart in
                    play(movie, edition, fromStart)
                }
            }
        }
    }
}

/// One film: the whole card plays it, and holding it opens the menu with the television, the beginning and
/// the versions. On a shelf it is a picture with a title and a quiet line under it; in a list the words stand
/// beside the picture and the television has its own button at the end of the row.
///
/// The words keep their lines whether they need them or not, so every card of a shelf is the same height: a
/// shelf takes its height from a card, and a longer title further on used to be cut off.
struct FilmCard: View {
    enum Style { case card, row }

    @Environment(MediaPlayer.self) private var media
    @Environment(ScreensStore.self) private var screens
    @Environment(\.dynamicTypeSize) private var typeSize
    let movie: TheaterMovie
    /// The folder the card sits in: a screen asked for it keeps to that album for next and previous.
    var album: String?
    /// The width of the picture.
    let width: CGFloat
    var style: Style = .card
    /// *Continue watching* and the lists say what is left; the other shelves say how long the film is.
    var showsRemaining = false
    /// A series' page shows the film's place in it.
    var showsPlace = false
    /// A press: the edition to play, nil for the one that plays, and whether from the beginning.
    let play: (_ edition: TheaterFilm?, _ fromStart: Bool) -> Void
    /// The line the screen answers with, in the place of the quiet line.
    @State private var castNotice: CastNotice?
    @State private var noTvSheet = false

    var body: some View {
        content
            // The card's own body reads the house's screens, never the button: a folder's cards mount
            // together and ask once between them.
            .readsScreens(while: { castItem }, clearing: $castNotice)
            .sheet(isPresented: $noTvSheet) { NoTvSheet() }
    }

    @ViewBuilder private var content: some View {
        switch style {
        case .card:
            playArea {
                VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                    picture
                    caption
                }
                .frame(width: width, alignment: .leading)
            }
        case .row:
            HStack(spacing: LucinaTokens.Space.sm) {
                playArea {
                    HStack(spacing: LucinaTokens.Space.md) {
                        picture
                        caption.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                // The television button, a sibling of the play area and not inside it. The plain material,
                // not the hero's glass: a folder is one of these per row (TC-C071 fix2).
                PlayOnTvButton(item: { castItem }, notice: $castNotice, title: movie.playing.film.title,
                               always: true, surface: .material)
            }
        }
    }

    private var castItem: CastRequest? {
        CastRequest(kind: .video, item: movie.playing.id, scope: .films, album: album ?? movie.playing.film.album)
    }

    private var picture: some View {
        FilmPicture(film: movie.playing.film, width: width, progress: media.progress(of: movie.playing.film))
            .overlay(alignment: .topLeading) { cornerMark }
    }

    /// Title and quiet line. A large text size gives the title a second line, on every card alike.
    private var caption: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.xs / 2) {
            Text(verbatim: title)
                .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                .foregroundStyle(Theme.text)
                .lineLimit(style == .row || typeSize >= .accessibility1 ? 2 : 1, reservesSpace: style == .card)
            quietLine
                .font(LucinaTokens.Fonts.caption2)
                .foregroundStyle(Theme.textSecondary)
                .lineLimit(style == .row && castNotice != nil ? 2 : 1, reservesSpace: style == .card)
                .minimumScaleFactor(0.8)
        }
        .multilineTextAlignment(.leading)
    }

    /// The film's name, with its place in front of it on a series' page. An episode's name already says it.
    private var title: String {
        guard showsPlace, let place = movie.place, !TheaterRules.isShow([movie]) else { return movie.name }
        return "\(place). \(movie.name)"
    }

    private var quietLine: Text {
        if let castNotice { return castNotice.line }
        return Text(verbatim: TheaterRules.line(of: movie, progress: media.progress(of: movie.playing.film),
                                                showsRemaining: showsRemaining))
    }

    private var placeWords: Text {
        guard showsPlace, let place = movie.place else { return Text(verbatim: "") }
        return Text("\(place) in the series")
    }

    /// The film itself: a press plays it, a hold opens its menu.
    private func playArea<Inside: View>(@ViewBuilder _ inside: () -> Inside) -> some View {
        Button { play(nil, false) } label: {
            inside().contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu { menu }
        .accessibilityValue(placeWords)
        .accessibilityIdentifier("film-\(movie.key)")
    }

    @ViewBuilder private var menu: some View {
        Button { play(nil, false) } label: {
            Label(media.progress(of: movie.playing.film) == nil ? "Play" : "Resume", systemImage: "play.fill")
        }
        if media.progress(of: movie.playing.film) != nil || media.isFinished(movie.playing.film) {
            Button { play(nil, true) } label: { Label("Play from the beginning", systemImage: "backward.end.fill") }
        }
        // More than one file for the film: the editions in their own words, the one that plays marked.
        if movie.hasVersions {
            Divider()
            Section("Version") {
                ForEach(movie.editions) { edition in
                    Button { play(edition, false) } label: {
                        if edition.id == movie.playing.id {
                            Label(words(edition), systemImage: "checkmark")
                        } else {
                            Text(verbatim: words(edition))
                        }
                    }
                    .accessibilityIdentifier("version-\(edition.id)")
                }
            }
        }
        Divider()
        holdTvRows
    }

    /// What an edition is called in the *Version* menu: its own words, or the file's title when nothing says.
    private func words(_ edition: TheaterFilm) -> String {
        TheaterRules.editionWords(edition) ?? edition.film.title
    }

    /// Press and hold's third fact: the screens of the house by name, or the words about a TV that is not
    /// set up. The rows are the same list the button opens, an asleep screen reads as one, and a row that is
    /// pressed is the button's press (below), so the menu cannot ask twice (TC-C071 fix2).
    @ViewBuilder private var holdTvRows: some View {
        let playable = screens.playableScreens(for: .video)
        if playable.isEmpty {
            Button { noTvSheet = true } label: { Label("Play on TV", systemImage: "tv") }
        } else {
            Section("Play on TV") {
                ForEach(playable) { screen in
                    Button { cast(screen) } label: {
                        if screen.online {
                            Text(screen.name)
                        } else {
                            Text(screen.name) + Text(verbatim: " · ") + Text("Offline")
                        }
                    }
                    .disabled(!screen.online || screens.pressing == movie.playing.id)
                    .accessibilityIdentifier("playOnTv-\(screen.id)")
                }
            }
        }
    }

    /// A row of the hold menu asking one screen for the film: the button's own press, through the store, with
    /// the store's word for a press already out (TC-C071 fix2). It was a second route to the same POST with no
    /// guard at all, so two quick picks of two rows were two requests and the answer of the first landed twice.
    private func cast(_ screen: CastScreen) {
        guard let asked = castItem,
              PlayOnTvButton.canPress(screen: screen, busy: screens.pressing == movie.playing.id, item: asked) else { return }
        Task { @MainActor in
            // The line of the answer replaces the line of the press before it, not after.
            castNotice = nil
            castNotice = await screens.ask(asked, on: screen)
        }
    }

    /// The picture's other corner: *On TV* while a screen has the film, else what the phone itself is
    /// doing with it.
    @ViewBuilder private var cornerMark: some View {
        if screens.onTvScreen(for: movie.playing.id) != nil {
            TheaterOnTvMark().padding(LucinaTokens.Space.sm)
        } else if media.current?.id == movie.playing.id {
            Image(systemName: media.isPlaying ? "speaker.wave.2.fill" : "pause.fill")
                .font(LucinaTokens.Fonts.caption).foregroundStyle(.white)
                .padding(6).background(.black.opacity(0.55), in: Circle()).padding(6)
        } else if media.isFinished(movie.playing.film) {
            Image(systemName: "checkmark.circle.fill")
                .font(LucinaTokens.Fonts.callout).foregroundStyle(.white, Theme.accentFill)
                .padding(6)
                .accessibilityLabel("Watched")
        }
    }
}
