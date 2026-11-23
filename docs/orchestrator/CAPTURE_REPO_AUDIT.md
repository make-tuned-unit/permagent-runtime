# Permagent Capture: repository audit (Gate 0)

2026-11-23, branch `feat/capture-ios-20261123` from `921b4d334`. Every claim below
was read from the repo or produced by a command run in this worktree. Spec:
`docs/design/PERMAGENT_CAPTURE_IOS_HANDOFF_2026-11-23.md` section 3 (items numbered to match).

Three things are called "inbox" here and are NOT the same:
1. iOS `InboxView` (`ios/PermagentMobile/PermagentMobile/Views.swift:298`) = the **Decisions** approval queue (`GET /api/decisions`, tab "Decisions").
2. Hub `/api/inbox` (`crates/goose-server/src/routes/inbox.rs`, `crates/goose/src/inbox.rs`) = the **downloads/file** inbox, table `inbox_files`.
3. Agent platform extension `inbox` (`crates/goose/src/agents/platform_extensions/inbox_tools.rs`) = tools over **decisions** (`list_pending_decisions`, `answer_decisions`).
Capture is a fourth thing: saved material from other apps. It is deliberately not a Decision.

## 1. iOS targets, toolchain, signing (items 1, 8)

- Project: `ios/PermagentMobile/project.yml` (XcodeGen 2.46.0 is the source of truth; `.xcodeproj` AND `PermagentMobile/Info.plist` are generated and COMMITTED; CI runs `xcodegen generate` first, `.github/workflows/ci.yml:226-240`). The committed pbxproj was stale before this work (commit `bec53ef04` regenerates it with no spec change). A second, nested `PermagentMobile.xcodeproj/PermagentMobile.xcodeproj` is also tracked; untouched.
- Targets before: `Permagent` (iOS app, `ai.permagent.ios`), `PermagentWatch` (`ai.permagent.ios.watchkitapp`), `PermagentTests` (hosted-app-free logic tests, compile files under test directly). iOS 17.0 / watchOS 10.0, Swift 6.0, bundleIdPrefix `ai.permagent`, team `Z58XSBM78S` (Atlas Atlantic). Debug = `CODE_SIGNING_ALLOWED: NO`; Release = automatic signing.
- Language: SwiftUI throughout (`PermagentApp.swift` `@main`), UIKit only where needed. Brand tokens `PermagentMobile/Theme.swift` (colors, Manrope/Inter fonts, `RaisedCard`, `SparkEmptyState`), `DesignPolicy.swift`.
- Existing before this work: **no** Share Extension, **no** App Group, **no** entitlements file, **no** `keychain-access-groups`, no URL types, no `onOpenURL`, no associated domains, no BGTask (command: `grep -rnE "CFBundleURLTypes|onOpenURL|applinks|associated-domains|BGTask|application-groups|keychain-access-groups" ios` hit only `AppRoute` unrelated lines). Only `UIBackgroundModes: audio`. Deep links are an in-process `AppRoute` (`Shared/AppRoute.swift`) used by Siri/App Intents.
- This laptop: `xcodebuild -version` = **Xcode 27.2 (27B52)**, simulators iOS 27.2 (iPhone 17 etc.). (The brief said 26.x; it is 27.2. The mini `m1` was not used.) No SDK or deployment-target settings were changed.
- Tests/CI: `PermagentTests` scheme, 166 tests before this work, 209 after (Capture adds 43). One pre-existing failure outside Capture: `VoiceProtocolFixtureTests` looks for `ASTRA_RULING_VOICE.md` at the repo root, which is not tracked, so it fails in any clean worktree (not caused by this branch).

## 2. Device-token / credential model (item 3)

- Phone pairs to the owner's Mac hub: `POST /pair/claim` exchanges a 10-minute single-use code for a per-device bearer token (`crates/goose-server/src/routes/devices.rs`, `device_registry.rs`; scopes `full` | `voice_only`). Stored by `KeychainStore` (`APIClient.swift:844`) with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, **no access group**, so an extension cannot read it today.
- Decision: the extension never gets the token. Giving it a Keychain access group would hand a `full`-scope token (every bearer route) to a second binary for no benefit, since the hub is frequently unreachable from the phone anyway (it is a Mac on a tailnet; `ATS` exception for `ts.net` in `project.yml`). Spec 6.2 permits this ("preferred for offline-first apps").
- If a later gate wants direct extension upload, the smallest safe step is a new narrowly scoped device scope (`capture_only`, like `voice_only`) minted by the phone, not sharing the full token. Not built.

## 3. Chosen durable handoff (item 8 and spec 6.2)

**The extension writes ONLY to an App Group store, with atomic, file-protected writes, no network and no hub token. The host app reads it now and drains it to the hub in Gate 2.**

Why, with evidence:
- Offline is the normal case here (hub is a Mac; `HubSession`/`MeetingUploader` already assume the phone is away from it). The repo's own precedent is a durable local queue drained later: `MeetingQueue.swift` (`RecordingStore`) and `MeetingUploader.swift` ("nothing is deleted until the hub has it").
- Not copied from `RecordingStore`: it rewrites ONE `manifest.json` from ONE main-actor owner. An extension and the app are two processes; a rewritten manifest loses writes. `CaptureStore` is **one immutable file per capture**, named by idempotency key (`<root>/captures/<key>.json`), created with temp-write + fsync + `renamex_np(RENAME_EXCL)`, which is atomic and refuses to overwrite (the filesystem enforces idempotency). The extension never does read-modify-write. State that changes later (synced, enriched, archived) must live in app-owned files beside it. Unreadable files are moved to `quarantine/`, never deleted (the `RecordingStore` rule). Protection class `completeUntilFirstUserAuthentication` (repo convention). Bounded: 2,000 records, 256 KiB each.
- Idempotency is per submission: the sheet mints one key; a double tap is the same submission and is refused as duplicate; the same URL shared twice is two records (spec 6.3 and acceptance test 6).
- SQLite/Core Data in the shared container was rejected: multi-process WAL/locking risk for no gain over a directory of files at this scale.

Verified on the simulator (not assumed): an ad-hoc-signed build (`CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=-`, command-line override only, project settings untouched) gets `xcrun simctl get_app_container <udid> ai.permagent.ios groups` = `group.ai.permagent.ios -> .../Containers/Shared/AppGroup/<uuid>`, and the real extension, driven from Safari by XCUITest, wrote to it and the app listed it. **Plain Debug builds (`CODE_SIGNING_ALLOWED=NO`) have no entitlements, so `containerURL(forSecurityApplicationGroupIdentifier:)` is nil**; the code treats nil as an explicit error ("shared storage isn't available"), never a silent private directory.

## 4. Signing and entitlements needed (item 1, 8)

New: extension bundle id `ai.permagent.ios.share` (target `PermagentShare`, product `PermagentShare.appex`, display name "Permagent"); App Group `group.ai.permagent.ios` on BOTH the app (`Capture/Entitlements/Permagent.entitlements`) and the extension (`PermagentShare.entitlements`). No keychain group. Version keys: the extension carries the same `MARKETING_VERSION`/`CURRENT_PROJECT_VERSION` as the app (an embedded extension with a different build number is rejected on upload); `scripts/ios_build_number.sh` previously stamped only the FIRST occurrence (app), leaving Watch (and now the extension) stale. It now stamps all occurrences. Portal registration cannot be done by the agent: see `docs/orchestrator/CAPTURE_OWNER_STEPS.md`.

## 5. Hub-side data, auth, agent (items 4, 5, 6) and the mapping for Gates 2 to 4

Facts:
- Backend = Rust daemon `crates/goose-server`, SQLite `permagent.db`, schema `SPECTRAL_SCHEMA_VERSION = 14` (`crates/goose/src/session/spectral_schema.rs:97`), additive idempotent migrations (`migrate_v12_to_v13` created `inbox_files`). Single-owner machine: no tenant column; "owner scoping" is the bearer token (`middleware/auth.rs`, `AuthPrincipal`) and per-device revocation. Every route is classified by `security/auth_audit.rs::classify` into `RouteClass` {Execute, Secrets, Spend, Mutate, Read, Status}.
- `inbox_files` does not fit: `disk_path TEXT NOT NULL`, `filename NOT NULL`, `status CHECK IN ('received','ingested','routed','deleted')`, file-centric. A URL/text capture has no file. Do not overload it.
- Agent reads the app's surfaces through `platform_extensions/app_perception.rs` (`TabSurface{tab:"Inbox", reads:"inbox_files"}`, `observe_inbox` wraps text with `safe_text`) and through platform extensions (`inbox_tools.rs` pattern: typed tools, `answer_decisions` explicitly refuses model-initiated acts).
- Decisions (`routes/decisions.rs`, `crates/goose/src/decisions*.rs`) are the approval layer; `gate_classifier.rs` classifies risk; the Jev judge is in `crates/goose/src/decision/`. Cards/goals (`routes/cards.rs`) are the task layer.

Proposed mapping (smallest additive extension, Gate 2 and later; none built in Gate 1):
- **Storage**: new sibling table `captures` in the same module style as `inbox.rs` (`crates/goose/src/captures.rs`, schema v15, `apply_captures_schema`, additive), columns mirroring the record: `id, idempotency_key UNIQUE, created_at, content_kind, original_url, canonical_url, shared_text (third party), user_note (first party), intent, status, enrichment_status, last_error, device_id, agent_task_id`. `idempotency_key UNIQUE` makes the phone's retries safe.
- **API**: `POST /api/captures` (batch upsert by idempotency key; class `Mutate`), `GET /api/captures` (`Read`). Phone drain sends the app-side records with the existing per-device bearer token, from the host app only (never the extension). Routes added to `routes/mod.rs` like `inbox.rs`, with a `trust_boundary.rs`-style test.
- **Agent read**: a read-only platform extension `captures_tools` (list/search/get) modelled on `inbox_tools.rs`; results returned with an explicit trust envelope: `user_note`/`intent` under `owner_instruction`, everything else under `untrusted_source_content` (wrapped like `safe_text` in `app_perception.rs`). No tool that acts.
- **Work**: `research`/`task` intent never executes on arrival. Gate 4 creates a card/goal through the existing path and routes any consequential step through `gate_classifier` and the Decision Inbox. Jev may later propose a classification as a Decision; it never acts alone.
- **Activity**: emit via `permagent::events` (as `inbox_file_received` does) so the phone's `/events` stream and `activity.rs` journal show arrivals.
- **Phone-side state**: Gate 2 adds an app-owned `state/<key>.json` (synced/failed/retry_count) next to the immutable capture files.

## 6. iOS inbox placement (item 5)

Decisions is the approval queue and there are already 6 tabs (`MainTabs`, `PermagentApp.swift`), so no seventh tab and no change to Decisions. Capture is reached the way To-dos is: a `CAPTURES` card on Home (`CapturesCard`, one added line in `HomeView.swift`) pushing `CaptureInboxView` (newest first). Caveat: `RootView` shows `PairingView` when unpaired, so an unpaired phone cannot see the inbox even though capture works unpaired (see open questions).

## 7. Extension restrictions and design choices (item 8)

`APPLICATION_EXTENSION_API_ONLY=YES` on the extension target (compiler-proven extension safety; no `UIApplication`). Only `ShareViewController.swift` touches `NSExtensionContext`/`NSItemProvider`; each load is bounded by a 5 s timeout; cancellation maps to `cancelRequest(NSUserCancelledError)`. Activation rule is explicit (web URL x1, web page x1, text), not `TRUEPREDICATE`. Theme.swift/DesignPolicy/fonts are compiled into the extension (Watch precedent); one `#if !CAPTURE_EXTENSION` in `Theme.swift` keeps `AgentIdentity` (hence `APIClient`/token) out of the extension binary. Extension memory limit not exercised beyond a URL-sized payload.

## 8. Conflict list against the other iOS lines

Method: `git diff --name-only 921b4d334 -- ios scripts` vs `git diff --name-only HEAD...<branch> -- ios`.
- Files this branch touches that exist elsewhere: `project.yml`, `PermagentMobile.xcodeproj/project.pbxproj` (generated; always regenerate, never merge), `Info.plist` (generated), `DesignPolicy.swift`, `HomeView.swift`, `PermagentApp.swift`, `Theme.swift`, `scripts/ios_build_number.sh`. New files (no conflict): `Capture/**`, `CaptureInboxView.swift`, `PermagentMobileTests/CaptureTests.swift`, `PermagentCaptureUITests/**`.
- **vs `integrate/flow-batch2-all-20261107` (F7/F8)**: no file overlap beyond the generated project (that line touches `APIClient.swift`, `ChatStream.swift`, `HubWatchRelay.swift`, `Views.swift`, Watch files, `README.md`, `ChatStreamTests.swift`). Capture adds no edits to those. Clean.
- **vs `feat/motion-apple-20261118`**: overlaps in `HomeView.swift`, `PermagentApp.swift`, `Theme.swift`, `project.yml` (and the generated pbxproj). All my edits there are small, additive hunks: HomeView +3 lines (card), PermagentApp +preview cases and a preview host, Theme +1 `#if` guard, project.yml new target/sources. Expect textual conflicts only where the motion branch also edits nearby lines; resolve by keeping both. That branch's `Shared/Motion.swift` introduces `enum Motion` and also edits Theme.swift's `Motion`; Capture deliberately uses its own `CaptureMotion` (same token values as `docs/design/MOTION_RULES_2026-11-18.md`) so it compiles on both; after integration, swap `CaptureMotion.*` for `Motion.*` and add `Shared/Motion.swift` to the `PermagentShare` sources.
- `app/dogfood-next-20261119` has no iOS diff vs this branch's base.

## 9. What Instagram provides (item, spec 12.11)

NOT verified. It needs the owner's phone and Instagram login (`CAPTURE_OWNER_STEPS.md`, test 2). The parser is written for URL-only, URL + text, and text-only shares and never invents a caption. Record the real payload here after the device test.

## 10. Open questions for the owner

1. Hub storage: OK to add a `captures` table + `/api/captures` (schema v15) rather than reuse `inbox_files` (file-shaped) or notes (first-party text only)?
2. Unpaired visibility: should the Capture inbox be reachable before pairing (it works offline by design)? Today it hides behind `PairingView`.
3. Direct extension upload: stay queue-only (recommended), or mint a `capture_only` device scope later?
4. Integration order for the F7/F8 and motion lines (this branch merges cleanly with F7/F8; small hunks with motion).
5. Instagram: does a `research` note on a bare post link set the right expectation ("we only have the link")? The sheet currently says nothing about missing captions.
6. App Store: a share extension adds review surface (activation rule, privacy answers). Confirm the privacy nutrition label covers on-device-only storage in Gate 1.
