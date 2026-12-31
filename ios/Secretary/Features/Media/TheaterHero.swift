import SwiftUI

// The Theater's opener (TC-C071): the film to go on with, edge to edge, about 46 % of the page high,
// and the same picture blurred and dark behind the page's top. Words sit on the picture in one block —
// title, one quiet line, and a row of controls — so the film is the fact and the controls are the only
// glass. The row grows with the text sizes: the title wraps and the block makes the hero taller.

/// The film the page opens with: the most recently watched unfinished one, else the newest. The controls
/// are the film's: *Play* or *Resume* in accent, *Play on TV*, the round button that starts the film from the
/// beginning where a minute is saved, and — where the film has more than one file — *Version* with the
/// editions' own words (TC-C086).
struct TheaterHero: View {
    @Environment(MediaPlayer.self) private var media
    @Environment(ScreensStore.self) private var screens
    let movie: TheaterMovie
    /// The folder the hero sits in: a screen asked for it keeps to that album for next and previous.
    let album: String?
    /// The height of the picture: 46 % of the page, and the block of words can ask for more.
    let height: CGFloat
    /// A press: the edition to play, nil for the one that plays, and whether from the beginning.
    let play: (_ edition: TheaterFilm?, _ fromStart: Bool) -> Void
    /// The line the screen answers with, beside the button and outside its guard.
    @State private var castNotice: CastNotice?

    var body: some View {
        ZStack(alignment: .bottom) {
            picture
            VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                if screens.onTvScreen(for: movie.playing.id) != nil {
                    TheaterOnTvMark()
                        .padding(.bottom, LucinaTokens.Space.xs)
                }
                Text(verbatim: movie.name)
                    .font(LucinaTokens.Fonts.title)
                    .foregroundStyle(.white)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                Text(verbatim: line)
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(.white.opacity(0.86))
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                bar
                if let castNotice {
                    castNotice.line
                        .font(LucinaTokens.Fonts.caption2)
                        .foregroundStyle(.white.opacity(0.86))
                        .accessibilityIdentifier("castNotice")
                }
            }
            .padding(.horizontal, LucinaTokens.Space.gutter)
            .padding(.bottom, LucinaTokens.Space.lg)
            .frame(maxWidth: .infinity, alignment: .leading)
            // The darkening the words sit on, and it belongs to the block rather than to the picture: a
            // three-line title at an accessibility size makes the block taller than the picture's bottom
            // share, and then the first line sat on the bare photo (TC-C071 fix2). The band above fades the
            // floor into the picture so there is no line where the words begin, and the negative padding
            // keeps the block the height it lays out as.
            .padding(.top, Self.floorFade)
            .background(alignment: .bottom) { floor }
            .padding(.top, -Self.floorFade)
        }
        .frame(minHeight: height, alignment: .bottom)
        // A card, not one big button: the card's play area and its television button are siblings, so a
        // press of the picture and a press of the television are two presses.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("theaterHero")
        .readsScreens(while: { castItem }, clearing: $castNotice)
    }

    /// How far the darkening reaches above the words.
    private static let floorFade: CGFloat = LucinaTokens.Space.xxxl

    /// The picture edge to edge, filling whatever height the block of words asked for: the file that plays.
    private var picture: some View {
        Poster(path: movie.playing.film.posterUrl, kind: movie.playing.film.kind)
            .frame(maxWidth: .infinity, minHeight: height, maxHeight: .infinity)
            .clipped()
            .accessibilityHidden(true)
    }

    /// The darkening under the words: 0.86 of black wherever a line sits, which is 4.5:1 against white
    /// whatever the frame underneath is. It is a floor the block stands on, so it grows with the block
    /// instead of being a share of the picture (TC-C071 fix2).
    private var floor: some View {
        VStack(spacing: 0) {
            LinearGradient(colors: [.clear, .black.opacity(0.86)], startPoint: .top, endPoint: .bottom)
                .frame(height: Self.floorFade)
            Color.black.opacity(0.86)
        }
        .accessibilityHidden(true)
    }

    /// The row of controls, in the three shapes it takes: every word while they fit across the page, the
    /// television without its words when a Danish or an Italian label no longer does at 375 points, and the
    /// controls stacked when the text sizes leave nothing across. `ViewThatFits` takes the first shape that
    /// fits, and the television keeps its VoiceOver label in every one of them: the icon alone is not the
    /// fact. Nothing in a shape is flexible, so what it needs is what it asks for and the choice means
    /// something; the row is left-aligned by the block it sits in, not by a spacer.
    private var bar: some View {
        ViewThatFits(in: .horizontal) {
            controls(tvWords: true, stacked: false)
            controls(tvWords: false, stacked: false)
            controls(tvWords: true, stacked: true)
        }
        .padding(.top, LucinaTokens.Space.xs)
    }

    /// One shape of the row. Each control carries its own glass rather than sharing one pane, and each is 44
    /// for the finger, on the 4-point grid.
    @ViewBuilder private func controls(tvWords: Bool, stacked: Bool) -> some View {
        if stacked {
            VStack(alignment: .leading, spacing: LucinaTokens.Space.sm) { row(tvWords: tvWords) }
        } else {
            HStack(spacing: LucinaTokens.Space.sm) { row(tvWords: tvWords) }
        }
    }

    @ViewBuilder private func row(tvWords: Bool) -> some View {
        playButton
        PlayOnTvButton(item: { castItem }, notice: $castNotice, title: movie.playing.film.title,
                       showsTitle: tvWords, always: true, surface: .glass)
        // Only when there is a saved minute: without one, *Play* already starts at the beginning.
        if media.progress(of: movie.playing.film) != nil { fromStartButton }
        // The film has more than one file: its editions, in their own words (TC-C086).
        if movie.hasVersions { versionMenu }
    }

    /// *Play* or *Resume*: the one accent on the page's opener. The word stays on one line, so a long
    /// translation costs the row its width rather than a second line — which is what the shapes are for.
    private var playButton: some View {
        Button { play(nil, false) } label: {
            Label(media.progress(of: movie.playing.film) == nil ? "Play" : "Resume", systemImage: "play.fill")
                .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                .foregroundStyle(Theme.onAccent)
                .lineLimit(1)
                .padding(.horizontal, LucinaTokens.Space.lg)
                .frame(height: LucinaTokens.Space.tap)
                .background(Theme.accentFill, in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("heroPlay")
    }

    /// *From the beginning*: round, icon only, and only where a minute is saved.
    private var fromStartButton: some View {
        Button { play(nil, true) } label: {
            Image(systemName: "backward.end.fill")
                .font(LucinaTokens.Fonts.subheadline)
                .foregroundStyle(.white)
                .frame(width: LucinaTokens.Space.tap, height: LucinaTokens.Space.tap)
                .accessibilityLabel("Play from the beginning")
        }
        .buttonStyle(.plain)
        .theaterGlass(cornerRadius: LucinaTokens.Space.tap / 2)
        .accessibilityIdentifier("heroFromStart")
    }

    /// *Version*: the editions as the file names say them, the one that plays marked. Choosing one plays it
    /// now, and that file is what the film plays from then on (TC-C086).
    private var versionMenu: some View {
        Menu {
            ForEach(movie.editions) { edition in
                Button { play(edition, false) } label: {
                    if edition.id == movie.playing.id {
                        Label(words(edition), systemImage: "checkmark")
                    } else {
                        Text(verbatim: words(edition))
                    }
                }
                .accessibilityIdentifier("heroVersion-\(edition.id)")
            }
        } label: {
            Label("Version", systemImage: "rectangle.stack")
                .font(LucinaTokens.Fonts.subheadline.weight(.medium))
                .foregroundStyle(.white)
                .lineLimit(1)
                .padding(.horizontal, LucinaTokens.Space.md)
                .frame(height: LucinaTokens.Space.tap)
        }
        .buttonStyle(.plain)
        .theaterGlass(cornerRadius: LucinaTokens.Space.tap / 2)
        .accessibilityIdentifier("heroVersion")
    }

    /// What an edition is called: its own words, or the file's title when nothing says.
    private func words(_ edition: TheaterFilm) -> String {
        TheaterRules.editionWords(edition) ?? edition.film.title
    }

    /// What a press here would send: this film, in the folder it sits in.
    private var castItem: CastRequest? {
        CastRequest(kind: .video, item: movie.playing.id, scope: .films, album: album)
    }

    /// The one quiet line under the film's name: the year and the length, and what is left of it when the
    /// player has a minute saved. Where the server says nothing about films the line is the one the card has
    /// always shown: what is left or the length, then the edition after " - ".
    private var line: String {
        let file = movie.playing.film
        var remaining: String?
        if let p = media.progress(of: file), let d = file.duration, p < 1 {
            remaining = String(localized: "\(MediaFormat.time(d * (1 - p))) left")
        }
        let length = file.duration.map { MediaFormat.time($0) }
        if let film = movie.film {
            return TheaterRules.detail(year: film.year, remaining: remaining, length: length)
        }
        return TheaterRules.detail(remaining: remaining, length: length,
                                  edition: TheaterRules.split(file.title).edition)
    }
}

/// The hero's picture, blurred and dark, behind the page's top: the pills and the title bar sit on it and
/// the page reads as one picture rather than a banner over a list.
///
/// It is the *thumbnail*, drawn small and scaled up to the space it fills. What sits there is a wash of the
/// film's colours and not a second look at the poster, so it is not made of the full picture decoded again
/// and blurred at the page's width (TC-C071 fix2).
struct TheaterHeroBackdrop: View {
    /// The small picture's own side, in points. The blur happens on this and the scaling comes after it, so
    /// the work is this size whatever the page is; 8 points of it is the 34 the full-width blur was.
    private static let edge: CGFloat = 96

    let movie: TheaterMovie
    /// The space behind the page's top, as the page measures it.
    let size: CGSize

    var body: some View {
        Poster(path: movie.playing.film.thumbUrl ?? movie.playing.film.posterUrl, kind: movie.playing.film.kind)
            .frame(width: Self.edge, height: Self.edge)
            .clipped()
            .blur(radius: 8)
            // The scale covers the longer side, and the small picture is centred in the space it fills: a
            // blur has no edge to keep honest, and centring is what leaves no bare strip at either end.
            .scaleEffect(max(size.width, size.height) / Self.edge)
            .frame(width: size.width, height: size.height)
            .clipped()
            .overlay(Color.black.opacity(0.42))
            .accessibilityHidden(true)
    }
}
