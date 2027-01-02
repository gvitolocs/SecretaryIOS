import SwiftUI

/// Shared links (`/gallery/shared`): on top the pictures people added and that wait for the owner, each with ✓ and ✕,
/// then every link as a card. Icons carry their words as accessibility labels.
struct SharedAlbumsView: View {
    @Environment(GalleryStore.self) private var gallery
    @State private var store: SharedAlbumsStore?

    var body: some View {
        Group {
            if let store { SharedAlbumsList(store: store) } else { Color.clear }
        }
        .lucinaScreen()
        .navigationTitle("Shared")
        .navigationBarTitleDisplayMode(.large)
        .onAppear { if store == nil { store = SharedAlbumsStore(api: gallery.api) } }
    }
}

private struct SharedAlbumsList: View {
    let store: SharedAlbumsStore
    @State private var viewing: GuestPicture?
    @State private var sharing = false
    @State private var rejectingAll = false

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: LucinaTokens.Space.lg) {
                if let error = store.error {
                    Text(error)
                        .font(LucinaTokens.Fonts.footnote)
                        .foregroundStyle(Theme.negative)
                        .frame(maxWidth: .infinity)
                }
                if !store.waiting.isEmpty { waiting }
                ForEach(store.live) { share in
                    ShareCard(store: store, share: share)
                        .transition(.scale(scale: 0.9).combined(with: .opacity))
                }
                if store.loaded, store.live.isEmpty, store.waiting.isEmpty {
                    ContentUnavailableView("Nothing shared", systemImage: "link")
                        .padding(.top, 60)
                }
            }
            .padding(.horizontal)
            .padding(.bottom, LucinaTokens.Space.xxl)
        }
        .refreshable { await store.reload() }
        .task { await store.reload() }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { sharing = true } label: { Image(systemName: "plus") }
                    .accessibilityLabel("Share an album")
                    .accessibilityIdentifier("sharedAdd")
            }
        }
        .sheet(isPresented: $sharing) { NavigationStack { ShareAlbumView(store: store) }.lucinaSheet() }
        .fullScreenCover(item: $viewing) { GuestReview(store: store, picture: $0) }
        .sensoryFeedback(trigger: store.waiting.count) { old, new in new < old ? .success : nil }
    }

    @ViewBuilder private var waiting: some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            Label("\(store.waiting.count)", systemImage: "clock")
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.warning)
                .contentTransition(.numericText())
                .accessibilityLabel("Waiting for your approval: \(store.waiting.count)")
            Spacer()
            if store.waiting.count > 1 {
                RoundIcon("trash", label: "Reject all") { rejectingAll = true }
                    .confirmationDialog("Delete all of them?", isPresented: $rejectingAll, titleVisibility: .visible) {
                        Button("Delete", role: .destructive) { all(approve: false) }
                    }
                RoundIcon("checkmark", label: "Approve all", tone: .good) { all(approve: true) }
            }
        }
        .disabled(store.busy)
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 260), spacing: LucinaTokens.Space.md)], spacing: LucinaTokens.Space.md) {
            ForEach(store.waiting) { picture in
                GuestTile(store: store, picture: picture) { viewing = picture }
                    .transition(.scale(scale: 0.8).combined(with: .opacity))
            }
        }
    }

    private func all(approve: Bool) {
        let ids = store.waiting.map(\.id)
        Task { await store.decide(ids, approve: approve) }
    }
}

/// ✕ and ✓ for one picture.
private struct DecideButtons: View {
    let store: SharedAlbumsStore
    let picture: GuestPicture
    var size: CGFloat = 44
    var done: (Bool) -> Void

    var body: some View {
        HStack(spacing: size / 4) {
            RoundIcon("xmark", label: "Reject", tone: .onPicture, size: size) { done(false) }
            RoundIcon("checkmark", label: "Approve", tone: .good, size: size) { done(true) }
        }
        .disabled(store.busy)
    }
}

private struct GuestTile: View {
    let store: SharedAlbumsStore
    let picture: GuestPicture
    let open: () -> Void

    var body: some View {
        let out = store.leaving[picture.id]
        Color.clear
            .aspectRatio(4 / 3, contentMode: .fit)
            .overlay { GuestImage(store: store, picture: picture, mode: .fill) }
            .overlay {
                LinearGradient(colors: [.clear, .black.opacity(0.65)], startPoint: .center, endPoint: .bottom)
                    .allowsHitTesting(false)
            }
            .clipShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.card, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.card, style: .continuous))
            .onTapGesture(perform: open)
            .accessibilityElement()
            .accessibilityAddTraits(.isButton)
            .accessibilityLabel("Picture from \(picture.guest ?? String(localized: "Guest"))")
            .accessibilityIdentifier("guest-\(picture.id)")
            .overlay(alignment: .bottom) {
                HStack {
                    Text(picture.guest ?? String(localized: "Guest"))
                        .font(LucinaTokens.Fonts.headline)
                        .foregroundStyle(.white)
                        .lineLimit(1)
                        .allowsHitTesting(false)
                    Spacer()
                    DecideButtons(store: store, picture: picture) { approve in
                        Task { await store.decide([picture.id], approve: approve) }
                    }
                }
                .padding(LucinaTokens.Space.md)
            }
            // Approved flies up into the album, rejected falls away.
            .offset(y: out.map { $0 ? -28 : 28 } ?? 0)
            .scaleEffect(out == nil ? 1 : 0.9)
            .opacity(out == nil ? 1 : 0)
    }
}

/// A picture that only the owner may load; it fades in over the tile's own colour.
private struct GuestImage: View {
    let store: SharedAlbumsStore
    let picture: GuestPicture
    let mode: ContentMode
    @State private var image: UIImage?

    var body: some View {
        ZStack {
            if mode == .fill { Theme.field }
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .aspectRatio(contentMode: mode)
                    .transition(.opacity)
            } else {
                ProgressView()
            }
        }
        .task(id: picture.id) {
            image = nil
            let loaded = await store.preview(picture)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.25)) { image = loaded }
        }
    }
}

/// One picture on the whole screen. A decision brings up the next one; after the last it closes.
private struct GuestReview: View {
    let store: SharedAlbumsStore
    @State var picture: GuestPicture
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let out = store.leaving[picture.id]
        VStack(spacing: LucinaTokens.Space.lg) {
            GuestImage(store: store, picture: picture, mode: .fit)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .offset(y: out.map { $0 ? -60 : 60 } ?? 0)
                .scaleEffect(out == nil ? 1 : 0.85)
                .opacity(out == nil ? 1 : 0)
            VStack(spacing: LucinaTokens.Space.xxs) {
                Text(picture.guest ?? String(localized: "Guest")).font(LucinaTokens.Fonts.headline)
                Text(picture.title).font(LucinaTokens.Fonts.footnote).foregroundStyle(.white.opacity(0.6))
            }
            DecideButtons(store: store, picture: picture, size: 64) { approve in decide(approve) }
        }
        .foregroundStyle(.white)
        .padding(.bottom, LucinaTokens.Space.lg)
        .background(Color.black.ignoresSafeArea())
        .overlay(alignment: .topTrailing) {
            RoundIcon("xmark", label: "Close", tone: .onPicture) { dismiss() }.padding(.trailing)
        }
        .preferredColorScheme(.dark)
    }

    private func decide(_ approve: Bool) {
        let (list, id) = (store.waiting, picture.id)
        Task {
            let gone = await store.decide([id], approve: approve)
            guard gone.contains(id) else { return }
            if let next = SharedAlbumsStore.next(after: id, in: list, without: gone) { picture = next } else { dismiss() }
        }
    }
}

private struct ShareCard: View {
    @Environment(GalleryStore.self) private var gallery
    let store: SharedAlbumsStore
    let share: AlbumShare
    @State private var turningOff = false

    private var name: String { share.title ?? String(localized: "Shared photos") }

    var body: some View {
        VStack(spacing: 0) {
            Color.clear
                .aspectRatio(16 / 9, contentMode: .fit)
                .overlay {
                    AsyncImage(url: gallery.api().absolute(share.coverThumb), transaction: Transaction(animation: .easeOut(duration: 0.3))) { phase in
                        if let image = phase.image { image.resizable().aspectRatio(contentMode: .fill) } else { Theme.field }
                    }
                }
                .overlay { LinearGradient(colors: [.clear, .black.opacity(0.7)], startPoint: .center, endPoint: .bottom) }
                .clipped()
                .overlay(alignment: .bottomLeading) {
                    VStack(alignment: .leading, spacing: LucinaTokens.Space.xs) {
                        Text(name).font(LucinaTokens.Fonts.title3).lineLimit(1)
                        HStack(spacing: LucinaTokens.Space.md) {
                            Label("\(share.count)", systemImage: "photo").accessibilityLabel("\(share.count) items")
                            Label("\(share.views)", systemImage: "eye").accessibilityLabel("Opened \(share.views) times")
                            if let date = share.expires {
                                Label(date.formatted(.dateTime.day().month()), systemImage: "clock")
                            }
                            if share.allowOriginal { Image(systemName: "arrow.down.circle").accessibilityLabel("Originals can be downloaded") }
                        }
                        .font(LucinaTokens.Fonts.footnote)
                        .labelStyle(.titleAndIcon)
                        .opacity(0.85)
                    }
                    .foregroundStyle(.white)
                    .padding(LucinaTokens.Space.md)
                }
            HStack(spacing: LucinaTokens.Space.sm) {
                ShareLink(item: share.url, subject: Text(name)) { RoundIcon.face("square.and.arrow.up", tone: .accent) }
                    .accessibilityLabel("Share link")
                let on = share.allowUpload == true
                RoundIcon(on ? "photo.badge.checkmark" : "photo.badge.plus", label: on ? "Stop new pictures" : "Let people add pictures",
                          tone: on ? .selected : .plain) {
                    Task { await store.setUploads(share, !on) }
                }
                Spacer()
                RoundIcon("power", label: "Turn off link") { turningOff = true }
                    .confirmationDialog("Turn it off for good?", isPresented: $turningOff, titleVisibility: .visible) {
                        Button("Turn off link", role: .destructive) { Task { await store.turnOff(share) } }
                    }
            }
            .padding(LucinaTokens.Space.md)
        }
        .background(Theme.card)
        .clipShape(RoundedRectangle(cornerRadius: LucinaTokens.Radius.card, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("share-\(share.token)")
    }
}

/// Pick an album, how long the link works and what people may do; then hand the link out.
private struct ShareAlbumView: View {
    @Environment(GalleryStore.self) private var gallery
    @Environment(\.dismiss) private var dismiss
    let store: SharedAlbumsStore
    @State private var album: GalleryAlbum?
    @State private var days: Int? = 30
    @State private var originals = false
    @State private var uploads = true
    @State private var making = false
    @State private var made: AlbumShare?

    private var albums: [GalleryAlbum] { gallery.albums.filter { $0.count > 0 } }

    var body: some View {
        List {
            if let made {
                ShareLink(item: made.url, subject: Text(made.title ?? "")) {
                    Label(made.url.absoluteString, systemImage: "square.and.arrow.up").lineLimit(1).truncationMode(.middle)
                }
            } else {
                Section {
                    Picker(selection: $album) {
                        Text(verbatim: "–").tag(GalleryAlbum?.none)
                        ForEach(albums) { Text($0.title).tag(Optional($0)) }
                    } label: { Label("Album", systemImage: "rectangle.stack") }
                    Picker(selection: $days) {
                        Text("1 day").tag(Optional(1))
                        Text("7 days").tag(Optional(7))
                        Text("30 days").tag(Optional(30))
                        Text("Always").tag(Int?.none)
                    } label: { Label("Works for", systemImage: "clock") }
                    Toggle(isOn: $uploads) { Label("Others can add pictures", systemImage: "photo.badge.plus") }
                    Toggle(isOn: $originals) { Label("Originals", systemImage: "arrow.down.circle") }
                }
                Button { create() } label: {
                    Label("Create link", systemImage: "link").frame(maxWidth: .infinity).fontWeight(.semibold)
                }
                .disabled(album == nil || making)
            }
            if let error = store.error { Text(error).foregroundStyle(Theme.negative) }
        }
        .lucinaList()
        .navigationTitle("Share an album")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } } }
        .presentationDetents([.medium, .large])
        .task { await gallery.loadAlbums() }
    }

    private func create() {
        guard let album else { return }
        making = true
        Task {
            let link = await store.share(album, days: days, originals: originals, uploads: uploads)
            withAnimation(.spring(duration: 0.4)) { made = link }
            making = false
        }
    }
}

/// An icon in a circle, with its words for VoiceOver.
private struct RoundIcon: View {
    enum Tone { case plain, selected, accent, good, onPicture }

    let symbol: String
    let label: LocalizedStringKey
    var tone: Tone
    var size: CGFloat
    let action: () -> Void

    init(_ symbol: String, label: LocalizedStringKey, tone: Tone = .plain, size: CGFloat = 44, action: @escaping () -> Void) {
        self.symbol = symbol
        self.label = label
        self.tone = tone
        self.size = size
        self.action = action
    }

    var body: some View {
        Button(action: action) { Self.face(symbol, tone: tone, size: size) }
            .buttonStyle(Press())
            .accessibilityLabel(label)
    }

    static func face(_ symbol: String, tone: Tone, size: CGFloat = 44) -> some View {
        Image(systemName: symbol)
            .font(.system(size: size * 0.4, weight: .semibold))
            .contentTransition(.symbolEffect(.replace))
            .foregroundStyle(front(tone))
            .frame(width: size, height: size)
            .background(back(tone), in: Circle())
            .contentShape(Circle())
    }

    private static func front(_ tone: Tone) -> Color {
        switch tone {
        case .plain: Theme.text
        case .selected: Theme.accent
        case .accent: Theme.onAccent
        case .good: .black
        case .onPicture: .white
        }
    }

    private static func back(_ tone: Tone) -> Color {
        switch tone {
        case .plain: Theme.field
        case .selected: Theme.accentSoft
        case .accent: Theme.accentFill
        case .good: Theme.positive
        case .onPicture: .black.opacity(0.5)
        }
    }

    private struct Press: ButtonStyle {
        @Environment(\.isEnabled) private var enabled

        func makeBody(configuration: Configuration) -> some View {
            configuration.label
                .scaleEffect(configuration.isPressed ? 0.86 : 1)
                .opacity(enabled ? 1 : 0.5)
                .animation(.spring(duration: 0.3, bounce: 0.4), value: configuration.isPressed)
        }
    }
}
