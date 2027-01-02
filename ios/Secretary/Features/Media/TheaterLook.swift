import SwiftUI

// The look of the Theater (TC-C071): the Lucina glass of a control, the *On TV* mark a screen's answer
// leaves behind, and the card-shaped placeholders that hold a page's shape while the folders read.
// The glass is for controls only — text sits on solid token cards — and every piece here is the tokens:
// no new colours, no new radii.

extension View {
    /// The Lucina glass of a control: iOS 26 draws its own glass, an older system gets `ultraThinMaterial`
    /// in the same shape, and an owner who asked for no transparency gets a solid token card instead.
    func theaterGlass(cornerRadius: CGFloat = LucinaTokens.Radius.field) -> some View {
        modifier(TheaterSurfaceModifier(cornerRadius: cornerRadius, glass: true))
    }

    /// The same shape in the plain material, for a control a list repeats (TC-C071 fix2). A folder of sixty
    /// films is sixty `glassEffect` layers in one scroll if every card carries its own; the hero and the
    /// pills are one control each and keep the glass.
    func theaterMaterial(cornerRadius: CGFloat) -> some View {
        modifier(TheaterSurfaceModifier(cornerRadius: cornerRadius, glass: false))
    }
}

private struct TheaterSurfaceModifier: ViewModifier {
    @Environment(\.accessibilityReduceTransparency) private var noTransparency
    let cornerRadius: CGFloat
    let glass: Bool

    /// The shape is the same either way, and so is the solid token card an owner who asked for no
    /// transparency gets: what changes is only how much of the page shows through.
    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        if noTransparency {
            content.background(Theme.cardRaised, in: shape)
        } else if glass, #available(iOS 26.0, *) {
            content.glassEffect(in: .rect(cornerRadius: cornerRadius))
        } else if glass {
            content.background(.ultraThinMaterial, in: shape)
        } else {
            content.background(.regularMaterial, in: shape)
        }
    }
}

/// The small mark a film carries while a screen plays it. Accent, because this is the thing that is
/// playing; a word and an icon, because the screen's name is not the fact.
struct TheaterOnTvMark: View {
    var body: some View {
        Label("On TV", systemImage: "tv")
            .font(LucinaTokens.Fonts.caption2.weight(.semibold))
            .labelStyle(.titleAndIcon)
            .lineLimit(1)
            .padding(.horizontal, LucinaTokens.Space.sm)
            .padding(.vertical, LucinaTokens.Space.xs)
            .theaterGlass(cornerRadius: LucinaTokens.Radius.field)
            .accessibilityIdentifier("onTvMark")
    }
}

/// Card-shaped placeholders where the films will be, so the page keeps its shape while the folders read
/// and nothing jumps when they arrive. They are the page's only word for reading: VoiceOver hears the line,
/// and no spinner stands over them as well.
struct TheaterPlaceholders: View {
    let sizes: TheaterSizes

    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            TheaterPlaceholderLine(width: 150)
            TheaterPlaceholderRow(width: sizes.large)
            TheaterPlaceholderLine(width: 120)
            TheaterPlaceholderRow(width: sizes.small)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Loading films")
        .accessibilityIdentifier("theaterLoading")
    }
}

private struct TheaterPlaceholderRow: View {
    let width: CGFloat

    var body: some View {
        HStack(alignment: .top, spacing: LucinaTokens.Space.gridGap) {
            ForEach(0..<2, id: \.self) { _ in
                VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                    RoundedRectangle(cornerRadius: LucinaTokens.Radius.tile, style: .continuous)
                        .fill(Theme.field)
                        .frame(width: width, height: TheaterSizes.height(width))
                    TheaterPlaceholderLine(width: 90)
                }
            }
        }
    }
}

private struct TheaterPlaceholderLine: View {
    let width: CGFloat

    var body: some View {
        RoundedRectangle(cornerRadius: LucinaTokens.Space.xs, style: .continuous)
            .fill(Theme.field)
            .frame(width: width, height: LucinaTokens.Space.sm)
    }
}

/// The widths of the Theater, worked out from the page's width and nothing else (TC-C093). Every film
/// picture on the page is 16:9 in one of these widths, so a poster never decides how big a card is: the
/// pictures the server sends come in many shapes, and a card that took its size from one of them covered the
/// film beside it.
struct TheaterSizes: Hashable, Sendable {
    /// The page, edge to edge.
    let page: CGFloat

    /// Between the gutters.
    var inner: CGFloat { max(0, page - 2 * LucinaTokens.Space.gutter) }
    /// The opener: the whole width of a phone, and no wider than reads well on a bigger page.
    var hero: CGFloat { min(inner, 560) }
    /// *Continue watching*: one film and the start of the next.
    var large: CGFloat { min((page * 0.66).rounded(.down), 320) }
    /// Every other shelf and the series: two films and the start of a third.
    var small: CGFloat { min((page * 0.42).rounded(.down), 220) }
    /// A series' or a folder's page is a list: one film across on a phone, two where there is room.
    var columns: Int { page >= 700 ? 2 : 1 }
    /// One column of that list.
    var column: CGFloat {
        max(0, (inner - CGFloat(columns - 1) * LucinaTokens.Space.lg) / CGFloat(columns))
    }
    /// The picture at the start of a row of that list.
    var row: CGFloat { min((column * 0.38).rounded(.down), 200) }

    /// How high a picture of this width is.
    static func height(_ width: CGFloat) -> CGFloat { (width * 9 / 16).rounded(.down) }
}

/// A film's picture: a box of exactly this width, 16:9, with the poster filling it and cut at its edge. The
/// box is the size and the poster lies over it, so nothing the server sends can push a neighbour away. It is
/// the only way a poster gets onto the Theater's page.
struct FilmPicture: View {
    let film: MediaItem
    let width: CGFloat
    /// How far the owner has seen the film, drawn along the picture's own bottom edge.
    var progress: Double?

    var body: some View {
        FilmBox(width: width) { Poster(path: film.posterUrl, kind: film.kind).accessibilityHidden(true) }
            .overlay(alignment: .bottomLeading) {
                if let progress {
                    ZStack(alignment: .leading) {
                        Rectangle().fill(.black.opacity(0.5))
                        Rectangle().fill(Theme.accent).frame(width: width * min(1, max(0, progress)))
                    }
                    .frame(width: width, height: LucinaTokens.Space.xs)
                    .accessibilityLabel(Text("\(Int(progress * 100)) percent watched"))
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.tile, style: .continuous))
            // A poster is cut at the edge for the eye only: without this it would still take the finger beyond it.
            .contentShape(Rectangle())
    }
}

/// The box itself: what is put in it is shown inside it and never makes it bigger, whatever size it asks for.
struct FilmBox<Inside: View>: View {
    let width: CGFloat
    @ViewBuilder let inside: () -> Inside

    var body: some View {
        Color.clear
            .frame(width: width, height: TheaterSizes.height(width))
            .overlay { inside() }
            .clipped()
    }
}
