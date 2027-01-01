import SwiftUI

// The Theater's opener (TC-C071, laid out anew in TC-C093): the film to go on with. Its picture whole and
// 16:9 between the gutters, and under it — never on it — the title, one quiet line, and the row of controls.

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
    /// The width of the picture; its height follows.
    let width: CGFloat
    /// A press: the edition to play, nil for the one that plays, and whether from the beginning.
    let play: (_ edition: TheaterFilm?, _ fromStart: Bool) -> Void
    /// The line the screen answers with, beside the button and outside its guard.
    @State private var castNotice: CastNotice?

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
            // The picture plays the film too. VoiceOver has the button under it for the same thing.
            Button { play(nil, false) } label: {
                FilmPicture(film: movie.playing.film, width: width, progress: media.progress(of: movie.playing.film))
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHidden(true)
            .overlay(alignment: .topLeading) {
                if screens.onTvScreen(for: movie.playing.id) != nil {
                    TheaterOnTvMark().padding(LucinaTokens.Space.sm)
                }
            }
            .padding(.bottom, LucinaTokens.Space.xs)
            Text(verbatim: movie.name)
                .font(LucinaTokens.Fonts.title2)
                .foregroundStyle(Theme.text)
                .lineLimit(3)
                .fixedSize(horizontal: false, vertical: true)
            Text(verbatim: TheaterRules.line(of: movie, progress: media.progress(of: movie.playing.film),
                                             showsRemaining: true))
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
            bar
            if let castNotice {
                castNotice.line
                    .font(LucinaTokens.Fonts.caption2)
                    .foregroundStyle(Theme.textSecondary)
                    .accessibilityIdentifier("castNotice")
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, LucinaTokens.Space.gutter)
        // A card, not one big button: the card's play area and its television button are siblings, so a
        // press of the picture and a press of the television are two presses.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("theaterHero")
        .readsScreens(while: { castItem }, clearing: $castNotice)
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
}
