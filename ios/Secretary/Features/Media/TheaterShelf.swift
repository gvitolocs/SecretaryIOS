import SwiftUI

// The Theater's rows and cards (TC-C071). A shelf is a title with a count and a sideways row of cards;
// a card is a 16:9 picture with the saved progress along its bottom edge, the title and one quiet line.
// The television button is the card's *sibling* in a ZStack, never inside its play area: a button in a
// button never gets the press.

/// One shelf: a title with a count and a sideways row. *See all* is that folder's pill chosen, so the
/// shelf's grid is the same page with the filter on it.
struct TheaterShelfRow: View {
    let shelf: TheaterShelf
    /// The folder each film sits in: a screen asked for that film keeps to that album for next and previous.
    /// The page's own map, read per card, not a lookup that works it out again for each one.
    let albums: [String: String]
    let play: (TheaterFilm, Bool) -> Void
    let seeAll: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) {
            header
                .padding(.horizontal, LucinaTokens.Space.gutter)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(spacing: LucinaTokens.Space.gridGap) {
                    ForEach(shelf.films) { film in
                        FilmCard(film: film, album: albums[film.id], showsRemaining: shelf.id == TheaterShelf.continueID) { fromStart in
                            play(film, fromStart)
                        }
                        .frame(width: 220)
                    }
                }
                .padding(.horizontal, LucinaTokens.Space.gutter)
            }
        }
    }

    /// The title, its count and *See all*. A folder's name is shown as the server gave it: with the app's
    /// words in the catalog a folder called *Resume* or *Search films* would otherwise answer in Danish
    /// (TC-C071 fix2). The two built-in shelves are the app's own words and stay localized.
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
            if shelf.showsAll { SeeAllButton { seeAll(shelf.id) } }
        }
    }
}

/// The quiet control on a shelf's title: the same page with that folder's pill chosen, as a grid.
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

/// The chosen folder as a grid. *See all* comes here, and so does a pill.
struct TheaterGrid: View {
    let films: [TheaterFilm]
    let album: String?
    let play: (TheaterFilm, Bool) -> Void

    var body: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 160), spacing: LucinaTokens.Space.gridGap)],
                  alignment: .leading, spacing: LucinaTokens.Space.lg) {
            ForEach(films) { film in
                FilmCard(film: film, album: album) { fromStart in play(film, fromStart) }
            }
        }
    }
}

/// A film: its poster frame (16:9) with the saved progress along the bottom, the title, and the edition
/// after " - " ("Dansk dub + Dansk subs") as the one quiet line. The television button shares the
/// picture's corner from outside the play area, and press and hold has Play, From the beginning and the
/// screens of the house.
struct FilmCard: View {
    @Environment(MediaPlayer.self) private var media
    @Environment(ScreensStore.self) private var screens
    let film: TheaterFilm
    /// The folder this card sits in: a screen asked for this film stays inside that album.
    var album: String?
    var showsRemaining = false
    let play: (_ fromStart: Bool) -> Void
    /// The line the screen answers with, beside the button and outside its guard.
    @State private var castNotice: CastNotice?
    /// The card's own hold-menu route to the sheet a house without a TV needs.
    @State private var noTvSheet = false

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
            ZStack(alignment: .topTrailing) {
                card
                // The television button, a sibling of the play area and not inside it. The plain material,
                // not the hero's glass: a folder is one of these per card (TC-C071 fix2).
                PlayOnTvButton(item: { castItem }, notice: $castNotice, title: film.film.title,
                               always: true, surface: .material)
                    .padding(LucinaTokens.Space.sm)
            }
            if let castNotice {
                castNotice.line
                    .font(LucinaTokens.Fonts.caption2)
                    .foregroundStyle(Theme.textSecondary)
                    .accessibilityIdentifier("castNotice")
            }
        }
        // The card's own body reads the house's screens, never the button: the grid's thirty cards ask once
        // between them.
        .readsScreens(while: { castItem }, clearing: $castNotice)
        .sheet(isPresented: $noTvSheet) { NoTvSheet() }
    }

    /// What a press on this card would send: this film, in the folder the card sits in.
    private var castItem: CastRequest? { CastRequest(kind: .video, item: film.id, scope: .films, album: album) }

    private var card: some View {
        Button { play(false) } label: {
            VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                Poster(path: film.film.posterUrl, kind: film.film.kind)
                    .aspectRatio(16 / 9, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.tile))
                    .overlay(alignment: .bottom) { progressBar }
                    .overlay(alignment: .topLeading) { cornerMark }
                Text(name.name)
                    .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.text)
                    .lineLimit(2)
                Text(verbatim: line)
                    .font(LucinaTokens.Fonts.caption2)
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button { play(false) } label: {
                Label(media.progress(of: film.film) == nil ? "Play" : "Resume", systemImage: "play.fill")
            }
            if media.progress(of: film.film) != nil || media.isFinished(film.film) {
                Button { play(true) } label: { Label("Play from the beginning", systemImage: "backward.end.fill") }
            }
            Divider()
            holdTvRows
        }
        .accessibilityIdentifier("film-\(film.id)")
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
                    .disabled(!screen.online || screens.pressing == film.id)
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
              PlayOnTvButton.canPress(screen: screen, busy: screens.pressing == film.id, item: asked) else { return }
        Task { @MainActor in
            // The line of the answer replaces the line of the press before it, not after.
            castNotice = nil
            castNotice = await screens.ask(asked, on: screen)
        }
    }

    private var name: (name: String, edition: String?) { TheaterRules.split(film.film.title) }

    /// The one quiet line: what is left of the film or its length, then the edition.
    private var line: String {
        var remaining: String?
        if showsRemaining, let p = media.progress(of: film.film), let d = film.film.duration {
            remaining = String(localized: "\(MediaFormat.time(d * (1 - p))) left")
        }
        return TheaterRules.detail(remaining: remaining,
                                   length: film.film.duration.map { MediaFormat.time($0) },
                                   edition: name.edition)
    }

    @ViewBuilder private var progressBar: some View {
        if let p = media.progress(of: film.film) {
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Rectangle().fill(.black.opacity(0.45))
                    Rectangle().fill(Theme.accent).frame(width: geo.size.width * p)
                }
            }
            .frame(height: 4)
            .clipShape(UnevenRoundedRectangle(bottomLeadingRadius: LucinaTokens.Radius.tile, bottomTrailingRadius: LucinaTokens.Radius.tile))
            .accessibilityLabel(Text("\(Int(p * 100)) percent watched"))
        }
    }

    /// The picture's other corner: *On TV* while a screen has the film, else what the phone itself is
    /// doing with it. The television button holds the corner opposite to this one.
    @ViewBuilder private var cornerMark: some View {
        if screens.onTvScreen(for: film.id) != nil {
            TheaterOnTvMark().padding(LucinaTokens.Space.sm)
        } else if media.current?.id == film.id {
            Image(systemName: media.isPlaying ? "speaker.wave.2.fill" : "pause.fill")
                .font(LucinaTokens.Fonts.caption).foregroundStyle(.white)
                .padding(6).background(.black.opacity(0.55), in: Circle()).padding(6)
        } else if media.isFinished(film.film) {
            Image(systemName: "checkmark.circle.fill")
                .font(LucinaTokens.Fonts.callout).foregroundStyle(.white, Theme.accentFill)
                .padding(6)
                .accessibilityLabel("Watched")
        }
    }
}
