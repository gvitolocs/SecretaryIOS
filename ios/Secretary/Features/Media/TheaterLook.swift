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
    var body: some View {
        VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
            TheaterPlaceholderLine(width: 150)
            TheaterPlaceholderRow()
            TheaterPlaceholderLine(width: 120)
            TheaterPlaceholderRow()
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Loading films")
        .accessibilityIdentifier("theaterLoading")
    }
}

private struct TheaterPlaceholderRow: View {
    var body: some View {
        HStack(alignment: .top, spacing: LucinaTokens.Space.gridGap) {
            ForEach(0..<3, id: \.self) { _ in
                VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                    RoundedRectangle(cornerRadius: LucinaTokens.Radius.tile, style: .continuous)
                        .fill(Theme.field)
                        .aspectRatio(16 / 9, contentMode: .fit)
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
