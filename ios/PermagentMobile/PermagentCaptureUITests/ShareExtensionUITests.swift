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

    private func preview(_ screen: String, state: String? = nil, reset: Bool = false) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["--design-preview=\(screen)"] + (state.map { ["--capture-state=\($0)"] } ?? [])
            + (reset ? ["--capture-reset-store"] : [])
        app.launch()
        sleep(2)
        return app
    }

    func test1_inboxStartsEmpty() {
        let app = preview("captures", reset: true)   // start clean even if an earlier run left captures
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
        let appeared = note.waitForExistence(timeout: 30)
        if !appeared { shot("extension-did-not-appear") }
        XCTAssertTrue(appeared, "the Permagent share sheet did not appear")
        shot("sheet-empty-note")
        // The comment field is collapsed by default and opens on request.
        let disclosure = safari.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Add a comment you saw'")).firstMatch
        XCTAssertTrue(disclosure.waitForExistence(timeout: 5), "no comment disclosure")
        XCTAssertFalse(safari.descendants(matching: .any).matching(NSPredicate(format: "label == 'Comment you saw'")).firstMatch.exists,
                       "the comment field must start collapsed")
        note.tap()
        sleep(1)
        shot("sheet-note-focused")
        note.typeText("Research whether we could build this")
        safari.buttons["Research"].firstMatch.tap()
        sleep(1)   // let the selection animation settle before the screenshot
        shot("sheet-with-note")
        // Open the comment disclosure and paste a comment (third-party text).
        disclosure.tap()
        let comment = safari.descendants(matching: .any).matching(NSPredicate(format: "label == 'Comment you saw'")).firstMatch
        XCTAssertTrue(comment.waitForExistence(timeout: 5), "the comment field did not open")
        comment.tap()
        comment.typeText("This only works with a 40 minute timer")
        sleep(1)
        // The focused comment and its helper line must be fully in view above the
        // pinned Save bar (not clipped by it).
        let helper = safari.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'Permagent can'")).firstMatch
        let saveBar = safari.buttons["Save to Permagent"].firstMatch
        XCTAssertTrue(helper.waitForExistence(timeout: 5), "helper line missing")
        XCTAssertLessThanOrEqual(comment.frame.maxY, saveBar.frame.minY, "the comment field is clipped by the Save bar")
        XCTAssertLessThanOrEqual(helper.frame.maxY, saveBar.frame.minY, "the helper line is hidden behind the Save bar")
        shot("sheet-comment-open")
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
        for state in ["ready", "note", "comment", "error", "unsupported", "saved"] {
            let app = preview("capture-share", state: state)
            if state == "comment" {
                XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Add a comment you saw'")).firstMatch.exists)
                XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label == 'Comment you saw'")).firstMatch
                    .waitForExistence(timeout: 5), "a preview that carries a comment shows it open")
            }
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
    // A fresh install is unpaired, so a plain launch shows the REAL pairing screen
    // and real, tappable inbox (the DEBUG preview host disables taps).

    private func anyLabel(_ app: XCUIApplication, _ predicate: String) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: predicate)).firstMatch
    }

    /// Taps the pairing screen's Captures entry and waits for the banner.
    private func openEntry(_ app: XCUIApplication, screenshot: String? = nil) {
        let entry = app.buttons.matching(NSPredicate(format: "label CONTAINS 'on this iPhone'")).firstMatch
        XCTAssertTrue(entry.waitForExistence(timeout: 25), "no Captures entry on the pairing screen")
        sleep(3)   // the 2.5 s splash covers the pairing screen at launch
        if let screenshot { shot(screenshot) }
        entry.tap()
        let banner = anyLabel(app, "label == 'On this iPhone, not yet on your Mac'")
        if !banner.waitForExistence(timeout: 15) { shot("unpaired-inbox-did-not-open") }
        XCTAssertTrue(banner.exists, "the unpaired inbox does not say the captures are only on this iPhone")
    }

    private func openUnpairedInbox() -> XCUIApplication {
        let app = XCUIApplication()
        app.launch()
        openEntry(app)
        return app
    }

    func test5_unpairedPhoneReachesItsCapturesAndTheirDetail() {
        let app = XCUIApplication()
        app.launch()
        openEntry(app, screenshot: "unpaired-pairing-screen")
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 10),
                      "the capture saved from Safari is not listed while unpaired")
        shot("unpaired-inbox")
        // Detail: the pasted comment sits in its own card, apart from the note.
        app.staticTexts["example.com"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["COMMENT YOU PASTED"].waitForExistence(timeout: 10), "comment missing from the detail view")
        XCTAssertTrue(app.staticTexts["YOUR NOTE"].exists)
        XCTAssertTrue(app.staticTexts["This only works with a 40 minute timer"].exists)
        XCTAssertTrue(app.staticTexts["Research whether we could build this"].exists)
        shot("detail-with-comment")
    }

    // Last on purpose: it deletes what the earlier tests saved.
    func test6_deleteAllAsksFirstThenEmptiesTheInbox() {
        let app = openUnpairedInbox()
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 10))
        let deleteItem = anyLabel(app, "label BEGINSWITH 'Delete all captures'")
        app.buttons["More"].firstMatch.tap()
        XCTAssertTrue(deleteItem.waitForExistence(timeout: 5), "no Delete all item in the menu")
        deleteItem.tap()
        XCTAssertTrue(app.staticTexts["Delete all captures?"].waitForExistence(timeout: 5))
        shot("delete-all-confirm")
        // Anchored to the toolbar menu the dialog is a popover on iPhone with no
        // Cancel button; tapping outside it is the cancel gesture.
        let cancel = app.buttons["Cancel"].firstMatch
        if cancel.exists { cancel.tap() } else { app.coordinate(withNormalizedOffset: CGVector(dx: 0.1, dy: 0.6)).tap() }
        XCTAssertTrue(app.staticTexts["example.com"].firstMatch.waitForExistence(timeout: 5), "Cancel must not delete anything")
        app.buttons["More"].firstMatch.tap()
        XCTAssertTrue(deleteItem.waitForExistence(timeout: 5))
        deleteItem.tap()
        app.buttons["Delete all"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Nothing captured yet."].waitForExistence(timeout: 10))
        shot("unpaired-inbox-after-delete-all")
    }

    // ── Sync to the Mac: states and the one-time prompt (fabricated sample data) ──

    func test7_syncStatesAndTheHeldPromptInPreviewHost() {
        let states = preview("capture-states")
        for label in ["On your Mac", "Sending to your Mac", "Couldn't reach your Mac, will retry",
                      "Waiting for your choice", "On this iPhone only", "Your Mac couldn't accept this", "Saved on this iPhone"] {
            let row = states.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", label)).firstMatch
            XCTAssertTrue(row.waitForExistence(timeout: 10), "no row says \(label)")
        }
        shot("preview-sync-states")
        states.terminate()

        let held = preview("capture-held")
        XCTAssertTrue(anyLabel(held, "label == 'Send 3 earlier captures to this Mac?'").waitForExistence(timeout: 10))
        XCTAssertTrue(anyLabel(held, "label CONTAINS 'SAVED UNDER AN EARLIER PAIRING'").exists)
        XCTAssertTrue(anyLabel(held, "label CONTAINS 'SAVED BEFORE THIS IPHONE WAS PAIRED'").exists)
        // Each group offers all three choices, nothing is sent until one is chosen.
        for choice in ["Send", "Keep on phone", "Delete"] {
            XCTAssertGreaterThanOrEqual(held.buttons.matching(NSPredicate(format: "label == %@", choice)).count, 2, choice)
        }
        shot("preview-held-prompt")
        held.terminate()
    }
}
