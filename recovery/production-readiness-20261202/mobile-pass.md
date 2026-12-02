# iPhone and Watch companion pass

## Latest native acceptance

The disposable iPhone 17e run is documented in [agent-stress/iphone-17e-acceptance.md](agent-stress/iphone-17e-acceptance.md). It proves normal pairing UI entry, device registration, and paired Home readback. In Flight navigation was observed, but the Goals card and post-restart Keychain readback remain unverified because the isolated daemon had stopped. The disposable simulator was deleted after evidence capture; no owner device was touched.

## Scope and launch path

The generated Xcode project is `ios/PermagentMobile/PermagentMobile.xcodeproj`, scheme `Permagent`. Its iOS app embeds `PermagentWatch` and `PermagentShare` (`ios/PermagentMobile/project.yml`). On launch, `PermagentApp` starts the WatchConnectivity phone relay before SwiftUI bootstrap; the root presents Pairing until Keychain pairing resolves, then MainTabs (`PermagentApp.swift:23-27, 46-70`). High-frequency tabs are Home, Chat, Notes, Decisions, In Flight, and Control (`PermagentApp.swift`, `Views.swift`).

Watch is a two-action companion: Chat and Dictate. It sends through WatchConnectivity to the phone because watchOS cannot run Tailscale; the phone uses its existing hub pairing (`HubWatchRelay.swift:1-6`, `Shared/WatchBridge.swift:1-8`). Chat is enabled when paired or when standalone voice credentials exist; Dictate requires the paired phone relay (`PermagentWatch/WatchHomeView.swift:48-65, 111`). The Watch note path can queue recordings while the phone is unavailable and asks for a project before saving ambiguous/recovered transcripts (`WatchRelay.swift`, `WatchHomeView.swift:251-357`).

## Change

The hub's `/api/goals/active` endpoint means `Ready` plus `InProgress` (Rust `crates/goose/src/goal_state.rs`, `GoalState::is_active`). Home previously described the count as “goals running,” and the In Flight empty state implied only dispatched/running goals. Home now says “ready or in progress” (`HomeView.swift:84-85`); In Flight says which states appear (`Views.swift:635-639`). The screen also shows a loading indicator and a retry action on an empty failed request, so a hub/network error no longer looks like a successful empty result (`Views.swift:609-638, 684-695`).

## Verification

- Generic simulator build passed (exit 0), compiling `Permagent.app`, embedded `PermagentWatch.app`, and `PermagentShare.appex`:
  ```sh
  cd ios/PermagentMobile
  xcodebuild -project PermagentMobile.xcodeproj -scheme Permagent \
    -destination 'generic/platform=iOS Simulator' \
    -derivedDataPath /private/tmp/permagent-ios-derived -jobs 1 \
    CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY='' build -quiet
  ```
- `swiftc -frontend -parse` passed for HomeView, Views, WatchHomeView, WatchRelay, and Shared/WatchBridge.
- `git diff --check` passed for the changed iPhone files.
- No XCTest or UI test was run: those require selecting/booting a simulator, which this pass was instructed not to do. No product UI was launched and no app was installed.
- No screenshot was captured. The only available simulator runtime is iOS 27.2; no watchOS simulator runtime is installed. Device inventory reports an Apple Watch Ultra 2 but it is currently unavailable/unreachable, so there is no hardware interaction evidence. The already-booted owner iPhone simulator was left untouched.
- Build emitted existing warnings (including deprecated WatchKit extension delegate APIs and several Swift concurrency/Codable warnings); they did not block the generic build and were outside this scoped copy/state fix.

## Limits

This pass verifies compile-time integration only. Chat/voice, pairing, WatchConnectivity, microphone permission, background delivery, and actual visual layout still need a safe simulator or reachable hardware session before release.

## Earlier disposable iPhone build attempt (2026-12-02)

A fresh iPhone 17e simulator (iOS 27.2, UDID `7C9F0411-9D81-49A4-8BF8-B82B75DC1126`) completed first boot. A device-specific, unsigned Debug build was started with one Xcode job and DerivedData under `/private/tmp/permagent-20261202-iphone17e-derived`. Free disk fell from 4.0 GiB after boot to 1.0 GiB during compilation, below the 1.5 GiB floor; the build was interrupted before an app was produced or installed. The exact disposable simulator was shut down and deleted, and only that attempt's DerivedData was removed. The existing iPhone 18 Pro remains the sole booted simulator. That earlier build attempt produced no UI screenshot or Goals-flow result; later native acceptance is recorded above.

A read-only search found no existing iOS-simulator-compatible Permagent `.app` to install: the only Permagent bundle under `/private/tmp` was a macOS `Contents/MacOS` application from release-layout staging. Other simulator `.app` bundles found there belong to Evntally and are unrelated. No existing app was installed or simulator state changed during this search.
