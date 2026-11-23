import XCTest

/// End-to-end on a simulator, through the REAL Share Extension:
///   1. the inbox is empty on a fresh install,
///   2. Safari -> Page Menu -> Share -> Permagent -> note -> Save returns to Safari,
///   3. the saved item shows in the app's Capture inbox,
/// plus screenshots of the share-sheet states that are hard to reach on demand
/// (error, unsupported), rendered by the same SwiftUI view in the app's DEBUG
/// design-preview host (labelled as such in the report).
///
/// Methods are numbered because they share one install (one App Group store).
/// Run on a fresh install: `xcrun simctl uninstall <udid> ai.permagent.ios`.
///
/// REQUIRES AD-HOC SIGNING. Debug builds are `CODE_SIGNING_ALLOWED=NO` (CI
/// convention), which carries no entitlements and therefore no App Group, so
/// the extension could not write and tests 2 and 3 would fail. Run with the
/// command-line override (project settings are untouched):
///
///   xcodebuild -project PermagentMobile.xcodeproj -scheme PermagentCaptureUITests \
///     -destination 'platform=iOS Simulator,name=iPhone 17' \
///     CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=- test
final class ShareExtensionUITests: XCTestCase {
    override func setUp() { continueAfterFailure = false }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        a.name = name; a.lifetime = .keepAlways
        add(a)
    }

    private func preview(_ screen: String, state: String? = nil) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["--design-preview=\(screen)"] + (state.map { ["--capture-state=\($0)"] } ?? [])
        app.launch()
        sleep(2)
        return app
    }

    func test1_inboxStartsEmpty() {
        let app = preview("captures")
        XCTAssertTrue(app.staticTexts["Nothing captured yet."].waitForExistence(timeout: 10))
        shot("inbox-empty")
    }

    func test2_safariShareSavesAndReturnsToSafari() {
        let safari = XCUIApplication(bundleIdentifier: "com.apple.mobilesafari")
        safari.launch()
        // Opens the page directly; no dependency on Safari's address bar layout.
        // (The simulator has no internet, so the page itself does not load; the
        // URL is still what Safari shares.)
        XCUIDevice.shared.system.open(URL(string: "https://example.com/?utm_source=uitest")!)
        XCTAssertTrue(safari.wait(for: .runningForeground, timeout: 15))
        sleep(4)
        let menu = safari.buttons["MoreMenuButton"].firstMatch   // iOS 27: Share lives in the Page Menu
        XCTAssertTrue(menu.waitForExistence(timeout: 10))
        menu.tap()
        let share = safari.buttons["Share"].firstMatch.exists ? safari.buttons["Share"].firstMatch : safari.staticTexts["Share"].firstMatch
        XCTAssertTrue(share.waitForExistence(timeout: 5))
        share.tap()
        shot("safari-share-sheet")

        let permagent = safari.cells.matching(NSPredicate(format: "label == 'Permagent'")).firstMatch
        XCTAssertTrue(permagent.waitForExistence(timeout: 10), "Permagent is not in the share sheet")
        permagent.tap()

        let note = safari.descendants(matching: .any).matching(NSPredicate(format: "label == 'Your note'")).firstMatch
        XCTAssertTrue(note.waitForExistence(timeout: 10))
        shot("sheet-empty-note")
        note.tap()
        note.typeText("Research whether we could build this")
        safari.buttons["Research"].firstMatch.tap()
        sleep(1)   // let the selection animation settle before the screenshot
        shot("sheet-with-note")
        safari.buttons["Save to Permagent"].firstMatch.tap()
        // The "Saved" state is on screen for about 0.9 s, and XCUITest's tap waits
        // for the app to go idle, which can outlast that window; so the
        // confirmation is RECORDED (not asserted) here, and is asserted
        // deterministically in test4 (the "saved" preview state). What this test
        // can and does assert is the outcome: the sheet dismisses itself after
        // the write, and test3 then finds the record in the inbox.
        let saved = safari.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'Saved'")).firstMatch
        let sawSaved = saved.waitForExistence(timeout: 1)
        let note2 = XCTAttachment(string: "saw Saved confirmation in the real extension: \(sawSaved)")
        note2.name = "saved-confirmation-observed"; note2.lifetime = .keepAlways; add(note2)
        shot("sheet-saved")
        XCTAssertTrue(note.waitForNonExistence(timeout: 8), "the share sheet did not dismiss after saving")
        // Back on Safari's own UI (the page menu button is Safari's, not the extension's),
        // and Permagent was never brought to the foreground.
        XCTAssertTrue(safari.buttons["MoreMenuButton"].waitForExistence(timeout: 5))
        XCTAssertNotEqual(XCUIApplication(bundleIdentifier: "ai.permagent.ios").state, .runningForeground)
    }

    func test3_savedItemAppearsInTheInbox() {
        let app = preview("captures")
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["Research whether we could build this"].exists)
        XCTAssertTrue(app.staticTexts["Saved on this iPhone"].firstMatch.exists)
        shot("inbox-with-item")
    }

    func test4_shareSheetStatesInPreviewHost() {
        for state in ["ready", "note", "error", "unsupported", "saved"] {
            let app = preview("capture-share", state: state)
            if state == "saved" {
                XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'Saved'")).firstMatch
                    .waitForExistence(timeout: 5), "the saved state does not show a Saved confirmation")
            }
            if state == "error" {
                XCTAssertTrue(app.buttons["Save to Permagent"].exists || app.staticTexts["Try again"].exists)
                XCTAssertTrue(app.staticTexts["This iPhone is out of storage, so nothing was saved. Free some space and try again."].exists
                              || app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'out of storage'")).firstMatch.exists)
            }
            shot("preview-\(state)")
            app.terminate()
        }
    }

    // ── Unpaired phone ───────────────────────────────────────────────────────
    // A fresh install is unpaired, so a plain launch shows the pairing screen.

    func test5_unpairedPhoneReachesItsCapturesFromThePairingScreen() {
        let app = XCUIApplication()
        app.launch()
        let entry = app.buttons.matching(NSPredicate(format: "label CONTAINS 'on this iPhone'")).firstMatch
        XCTAssertTrue(entry.waitForExistence(timeout: 20), "no Captures entry on the pairing screen")
        shot("unpaired-pairing-screen")
        entry.tap()
        XCTAssertTrue(app.staticTexts["On this iPhone, not yet on your Mac"].waitForExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 10),
                      "the capture saved from Safari is not listed while unpaired")
        shot("unpaired-inbox")
    }

    // Last on purpose: it deletes what the earlier tests saved.
    func test6_deleteAllAsksFirstThenEmptiesTheInbox() {
        let app = preview("captures")
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 10))
        app.buttons["More"].firstMatch.tap()
        app.buttons["Delete all captures…"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Delete all captures?"].waitForExistence(timeout: 5))
        shot("delete-all-confirm")
        app.buttons["Cancel"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.exists, "Cancel must not delete anything")
        app.buttons["More"].firstMatch.tap()
        app.buttons["Delete all captures…"].firstMatch.tap()
        app.buttons["Delete all"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Nothing captured yet."].waitForExistence(timeout: 10))
        shot("inbox-after-delete-all")
    }
}
