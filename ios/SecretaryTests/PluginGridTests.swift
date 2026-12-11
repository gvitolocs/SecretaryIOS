import SwiftUI
import XCTest
@testable import Secretary

/// The Plugins grid and the store list, as the owner asked for them (2026-12-11): every app is one tile, a tile
/// carries a count only as a badge, and the store's one button says Installed, Get or Open. None of it needs a
/// server: these are the decisions the screens make out of the lists they are given.
@MainActor
final class PluginGridTests: XCTestCase {
    // MARK: Fixtures

    private enum Fixture {
        /// A bundle the owner handed over: it has a page, and Lucina has nothing to say about it.
        static let orders = """
        {"id":"orders-tracker","name":"Orders","version":"0.3","sourceKind":"manifest_url",
         "uiPath":"/ui/","apiPrefix":"/api","sourceUrl":"https://example.com/plugin.json","enabled":true,
         "installedAt":"2026-12-01T09:00:00Z","hasInlineUi":true,"icon":"shippingbox.and.arrow.backward"}
        """

        /// A service on Lucina's machine, installed out of her catalog.
        static let lucinaNotes = """
        {"id":"lucina-notes","name":"Notes","version":"1.0","sourceKind":"lucina","hasInlineUi":false}
        """

        /// A plugin whose manifest gives an asset instead of a symbol, and one that gives nothing.
        static let picture = """
        {"id":"with-picture","name":"Picture","version":"1.0","sourceKind":"bundle","icon":"assets/cover.png","hasInlineUi":true}
        """
        static let nameless = """
        {"id":"bare","name":"Bare","version":"1.0","sourceKind":"bundle","icon":"","hasInlineUi":true}
        """

        static let offered = """
        {"id":"lucina-ftp","name":"FTP","online":false,"installed":false}
        """
        /// A plugin the gateway keeps under a name Lucina's app already has.
        static let shadow = """
        {"id":"mail","name":"Other mail","version":"1.0","sourceKind":"bundle","hasInlineUi":true}
        """
        static let taken = """
        {"id":"lucina-notes","name":"Notes","version":"1.0","online":true,"installed":true}
        """
    }

    private func plugin(_ json: String) throws -> DynamicPlugin {
        try Fixtures.decode(DynamicPlugin.self, json)
    }

    private func offer(_ json: String) throws -> LucinaPluginOffer {
        try Fixtures.decode(LucinaPluginOffer.self, json)
    }

    private func builtin(_ id: String, _ title: String) -> Plugin {
        Plugin(id: id, icon: "square", title: LocalizedStringKey(title)) {}
    }

    // MARK: The tile

    func testOnlyAPositiveAnswerIsABadge() {
        XCTAssertNil(Plugin.count(nil), "the Server tile before its first look")
        XCTAssertNil(Plugin.count(0))
        XCTAssertNil(Plugin.count(-1))
        XCTAssertEqual(Plugin.count(3), 3)
    }

    func testAGlyphIsTheManifestsOwnSymbolWhenItHasOne() throws {
        XCTAssertEqual(Plugin.glyph(for: try plugin(Fixture.orders)), "shippingbox.and.arrow.backward")
    }

    func testAPuzzlePieceStandsForAPluginThatGivesNothingBetter() throws {
        XCTAssertEqual(Plugin.glyph(for: try plugin(Fixture.lucinaNotes)), "puzzlepiece.extension",
                       "no icon at all")
        XCTAssertEqual(Plugin.glyph(for: try plugin(Fixture.nameless)), "puzzlepiece.extension", "an empty one")
        XCTAssertEqual(Plugin.glyph(for: try plugin(Fixture.picture)), "puzzlepiece.extension",
                       "a picture this app cannot draw")
    }

    func testOnlyAWordIsASymbolName() {
        XCTAssertTrue(Plugin.isSymbol("box"))
        XCTAssertTrue(Plugin.isSymbol("puzzlepiece.extension"))
        XCTAssertTrue(Plugin.isSymbol("cart.badge.plus2"))
        XCTAssertFalse(Plugin.isSymbol(""))
        XCTAssertFalse(Plugin.isSymbol("x.png"), "a file is not a symbol")
        XCTAssertFalse(Plugin.isSymbol("icons/box"), "an address is not a symbol")
        XCTAssertFalse(Plugin.isSymbol("https://x/box.svg"), "a link is not a symbol")
        XCTAssertFalse(Plugin.isSymbol("my icon"), "a space is not a symbol")
    }

    func testTheStoreIsATileOfItsOwn() {
        XCTAssertEqual(Plugin.storeId, "store", "so the grid gives it the identifier plugin-store")
        XCTAssertFalse(Plugin.storeIcon.isEmpty)
    }

    // MARK: The store list

    func testTheStoreListsEveryAppOnce() throws {
        let rows = PluginStoreView.rows(builtins: [builtin("mail", "Mail"), builtin("notes", "Notes")],
                                       installed: [try plugin(Fixture.orders), try plugin(Fixture.lucinaNotes)],
                                       catalog: [try offer(Fixture.offered), try offer(Fixture.taken)])
        XCTAssertEqual(rows.map(\.id), ["mail", "notes", "orders-tracker", "lucina-notes", "lucina-ftp"],
                       "the built-ins, then what is installed, then what she still offers")
        XCTAssertEqual(rows.filter { $0.id == "lucina-notes" }.count, 1,
                       "an offer that came in is one row, not two")
    }

    func testTheTrailingButtonSaysInstalledGetOrOpen() throws {
        let rows = PluginStoreView.rows(builtins: [builtin("mail", "Mail")],
                                       installed: [try plugin(Fixture.orders), try plugin(Fixture.lucinaNotes)],
                                       catalog: [try offer(Fixture.offered), try offer(Fixture.taken)])
        let byId = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0) })
        XCTAssertEqual(byId["mail"]?.action, .installed, "a built-in is already here")
        XCTAssertEqual(byId["orders-tracker"]?.action, .installed, "a bundle the owner put on the gateway")
        XCTAssertEqual(byId["lucina-notes"]?.action, .open, "the offer she pressed Get on, now in")
        XCTAssertEqual(byId["lucina-ftp"]?.action, .get)
    }

    func testTheWordsOnTheButtons() {
        XCTAssertEqual(StoreRowAction.installed.rawValue, "Installed")
        XCTAssertEqual(StoreRowAction.get.rawValue, "Get")
        XCTAssertEqual(StoreRowAction.open.rawValue, "Open")
    }

    func testOnlyAnInstalledPluginIsRemovable() throws {
        let rows = PluginStoreView.rows(builtins: [builtin("mail", "Mail")],
                                       installed: [try plugin(Fixture.orders)],
                                       catalog: [try offer(Fixture.offered)])
        let byId = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0) })
        XCTAssertEqual(byId["orders-tracker"]?.plugin?.id, "orders-tracker", "a swipe removes it")
        XCTAssertNil(byId["mail"]?.plugin, "a built-in cannot be removed")
        XCTAssertNil(byId["lucina-ftp"]?.plugin, "an offer has nothing to remove yet")
    }

    func testTheButtonOfAnInstalledPluginFollowsWhereItCameFrom() throws {
        XCTAssertEqual(PluginStoreView.action(for: try plugin(Fixture.lucinaNotes)), .open)
        XCTAssertEqual(PluginStoreView.action(for: try plugin(Fixture.orders)), .installed)
        XCTAssertEqual(PluginStoreView.action(for: try plugin(Fixture.picture)), .installed)
    }

    func testAnIdThatTurnsUpTwiceIsStillOneRow() throws {
        let rows = PluginStoreView.rows(builtins: [builtin("mail", "Mail")],
                                       installed: [try plugin(Fixture.shadow), try plugin(Fixture.shadow)],
                                       catalog: [try offer(Fixture.offered)])
        XCTAssertEqual(rows.map(\.id), ["mail", "lucina-ftp"],
                       "the list wants its ids apart, and the app Lucina already has stays the row")
        XCTAssertNil(rows.first?.plugin, "a borrowed name does not make the built-in removable")
    }

    func testARowCarriesTheNameTheServerWrote() throws {
        let rows = PluginStoreView.rows(builtins: [builtin("mail", "Mail")],
                                       installed: [try plugin(Fixture.orders)],
                                       catalog: [try offer(Fixture.offered)])
        let byId = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0) })
        XCTAssertEqual(byId["orders-tracker"]?.name, "Orders")
        XCTAssertEqual(byId["lucina-ftp"]?.name, "FTP")
        XCTAssertEqual(byId["mail"]?.name, "", "a built-in is named out of the string table")
        XCTAssertNotNil(byId["mail"]?.builtin, "and the row opens the built-in app")
    }
}
