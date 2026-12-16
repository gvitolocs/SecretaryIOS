import XCTest
import UIKit
@testable import Secretary

/// Which way the screen turns, and how big the viewer is, depends on whose computer it is: Lucina's desktop is
/// a wide 1280x800 screen, her phone is a portrait 540x1200 Waydroid screen. Full-screening the phone must not
/// lay the iPhone sideways.
@MainActor
final class ComputerViewTests: XCTestCase {
    func testTheAspectRatiosFollowTheSandbox() {
        let phone = LucinaComputerView.aspectRatio(for: "android")
        XCTAssertEqual(phone, 540.0 / 1200.0)
        XCTAssertLessThan(phone, 1.0, "her phone is taller than it is wide")

        let desktop = LucinaComputerView.aspectRatio(for: "workspace")
        XCTAssertEqual(desktop, 1280.0 / 800.0)
        XCTAssertGreaterThan(desktop, 1.0, "her desktop is wider than it is tall")
    }

    func testOnlyTheDesktopAsksForLandscape() {
        XCTAssertFalse(LucinaComputerView.requestsLandscapeOnFullScreen(for: "android"))
        XCTAssertTrue(LucinaComputerView.requestsLandscapeOnFullScreen(for: "workspace"))
    }

    func testThePhoneStaysPortraitFullScreen() {
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "android", fullScreen: true), .portrait)
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "android", fullScreen: false), .portrait)
    }

    func testTheDesktopTurnsLandscapeOnlyFullScreen() {
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "workspace", fullScreen: true), .allButUpsideDown)
        XCTAssertEqual(LucinaComputerView.fullScreenOrientationMask(for: "workspace", fullScreen: false), .portrait)
    }

    func testTheInlinePhoneIsCappedAndTheDesktopIsNot() {
        XCTAssertEqual(LucinaComputerView.inlineMaxHeight(for: "android", containerHeight: 800), 544)
        XCTAssertEqual(LucinaComputerView.inlineMaxHeight(for: "android", containerHeight: 900), 560,
                       "a tall screen still gives a phone-sized window")
        XCTAssertNil(LucinaComputerView.inlineMaxHeight(for: "workspace", containerHeight: 800))
    }

    /// Only the landscape desktop full screen hides the status bar: her phone stays portrait, and keeping
    /// the status bar keeps the safe area (and so the notch clearance) rock-solid on every iOS version.
    func testTheStatusBarIsHiddenOnlyForTheDesktopFullScreen() {
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "android", fullScreen: false))
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "android", fullScreen: true),
                       "her phone's full screen is portrait, with its own top bar")
        XCTAssertFalse(LucinaComputerView.hidesStatusBarInFullScreen(for: "workspace", fullScreen: false))
        XCTAssertTrue(LucinaComputerView.hidesStatusBarInFullScreen(for: "workspace", fullScreen: true))
    }

    func testTheViewerToolbarIsHiddenOnlyFullScreen() {
        XCTAssertFalse(LucinaComputerView.hidesViewerToolbar(fullScreen: false))
        XCTAssertTrue(LucinaComputerView.hidesViewerToolbar(fullScreen: true),
                      "the app's own bar is the only chrome in full screen")
    }
}
