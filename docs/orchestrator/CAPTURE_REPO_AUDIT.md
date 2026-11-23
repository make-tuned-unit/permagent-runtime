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

Durability (after review): the file is F_FULLFSYNCed, renamed with `RENAME_EXCL`, then the `captures/` directory is F_FULLFSYNCed before `save` returns; a record stranded in `tmp/` after a crash is recovered into `captures/`, never deleted; the reader quarantines only on a decode failure, never on a read error.

Verified on the simulator (not assumed): an ad-hoc-signed build (`CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=-`, command-line override only, project settings untouched) gets `xcrun simctl get_app_container <udid> ai.permagent.ios groups` = `group.ai.permagent.ios -> .../Containers/Shared/AppGroup/<uuid>`, and the real extension, driven from Safari by XCUITest, wrote to it and the app listed it. **Plain Debug builds (`CODE_SIGNING_ALLOWED=NO`) have no entitlements, so `containerURL(forSecurityApplicationGroupIdentifier:)` is nil**; the code treats nil as an explicit error ("shared storage isn't available"), never a silent private directory.

## 4. Signing and entitlements needed (item 1, 8)

New: extension bundle id `ai.permagent.ios.share` (target `PermagentShare`, product `PermagentShare.appex`, display name "Permagent"); App Group `group.ai.permagent.ios` on BOTH the app (`Capture/Entitlements/Permagent.entitlements`) and the extension (`PermagentShare.entitlements`). No keychain group. Version keys: the extension carries the same `MARKETING_VERSION`/`CURRENT_PROJECT_VERSION` as the app (an embedded extension with a different build number is rejected on upload); `scripts/ios_build_number.sh` previously stamped only the FIRST occurrence (app), leaving Watch (and now the extension) stale. It now stamps all occurrences. Portal registration cannot be done by the agent: see `docs/orchestrator/CAPTURE_OWNER_STEPS.md`.

## 5. Hub-side data, auth, agent (items 4, 5, 6) and the mapping for Gates 2 to 4

Facts:
- Backend = Rust daemon `crates/goose-server`, SQLite `permagent.db`, schema `SPECTRAL_SCHEMA_VERSION = 14` (`crates/goose/src/session/spectral_schema.rs:97`), additive idempotent migrations (`migrate_v12_to_v13` created `inbox_files`). Single-owner machine: no tenant column; "owner scoping" is the bearer token (`middleware/auth.rs`, `AuthPrincipal`) and per-device revocation. Every route is classified by `security/auth_audit.rs::classify` into `RouteClass` {Execute, Secrets, Spend, Mutate, Read, Status}.
- `inbox_files` does not fit: `disk_path TEXT NOT NULL`, `filename NOT NULL`, `status CHECK IN ('received','ingested','routed','deleted')`, file-centric. A URL/text capture has no file. Do not overload it.
- Agent reads the app's surfaces through `platform_extensions/app_perception.rs` (`TabSurface{tab:"Inbox", reads:"inbox_files"}`, `observe_inbox` wraps text with `safe_text`) and through platform extensions (`inbox_tools.rs` pattern: typed tools, `answer_decisions` explicitly refuses model-initiated acts).
- Decisions (`routes/decisions.rs`, `crates/goose/src/decisions*.rs`) are the approval layer; `gate_classifier.rs` classifies risk; the Jev judge is in `crates/goose/src/decision/`. Cards/goals (`routes/cards.rs`) are the task layer.

Proposed mapping (smallest additive extension, Gate 2 and later; none built in Gate 1). Corrected after the Opus review of 2026-11-23:
- **Storage**: new sibling table `captures`, next to `inbox.rs` in style (`crates/goose/src/captures.rs`, `apply_captures_schema` run on every boot like `apply_inbox_schema` at `spectral_schema.rs:758`). **Migration number**: not v15 (that is taken: `migrate_v14_to_v15` exists and `SPECTRAL_SCHEMA_VERSION = 14` is only the fresh-database stamp). The chain currently ends at `migrate_v61_to_v62` (`crates/goose/src/session/session_manager.rs:3686`, `version < 62`); take the next free number at integration time, coordinated with unmerged branches. Columns mirror the record: `id, idempotency_key UNIQUE, created_at, content_kind, original_url, canonical_url, shared_text (third party), user_note (first party), intent, status, enrichment_status, last_error, device_id (from AuthPrincipal), pairing_id, agent_task_id`.
- **API**: `POST /api/captures` is insert-or-ignore keyed on `idempotency_key`; the same key with different content returns 409 and never overwrites. Server-side limits match the phone (note 2,000 chars, shared text 20,000, URL 8,192). `GET /api/captures` for listing. Default route classes already fit (unmatched POST = Mutate, GET = Read, `auth_audit.rs:158-190`); pin that a `voice_only` credential is refused (`device_registry.rs:352-354`) in `crates/goose-server/tests/trust_boundary.rs`.
- **Agent read**: a read-only platform extension `captures_tools` (list/search/get) modelled on `inbox_tools.rs`. Inside each result, `owner_instruction` (`user_note` + `intent` ONLY) is plain; `quoted_text` (a comment the owner pasted) is never in `owner_instruction`, it is third-party and goes under `untrusted_source_content` (`shared_text`, `quoted_text`, extracted text, titles) is wrapped with `security/untrusted_content.rs::frame_untrusted_text` (the fence used at `agents/agent.rs:2882` and `agents/tool_execution.rs:431`). Do NOT use `app_perception::safe_text` for this (it is privacy redaction: it would rewrite URLs and the owner's note, and it is not an injection fence), and do NOT add the tools to `is_untrusted_origin_tool` (that would frame the whole result, including the owner's own instruction, as third-party data). If the agent should observe Captures through app perception, it needs its own `TabSurface` plus catalog entry (coverage test at `app_perception.rs:76-80`).
- **Approval seam** (corrected): not `gate_classifier.rs` (that maps Claude Code terminal-supervision gates to action classes). Capture work files a Decision with its own `action_class`, resolved by `decisions::tier_for_action_class` (`crates/goose/src/decisions.rs:1702`) against `risk_policy`. New classes (for example `capture_research`, `capture_task`) are left UNSEEDED, so they fail closed to Tier 2 until the owner sets a tier. Research that fetches the web is egress (`network_external`); its results are already framed by the existing web-tool framing. `research`/`task` intent never executes on arrival. Jev may only propose a classification as a Decision; it never acts alone.
- **Tasks**: cards belong to a project (`/api/projects/:project_id/cards`, `routes/cards.rs:1-30`).
  TODO(owner decision, Gate 4): which project receives `task` captures: a dedicated Inbox project, ask each time, or Jev proposes one as a Decision. Not decided here.
- **Activity**: emit through `permagent::events` like `inbox_file_received` (`routes/inbox.rs:111`); payload carries ids, host and intent only, never shared text or the note (spec section 13).
- **Phone-side state**: Gate 2 adds an app-owned `state/<key>.json` (synced/failed/retry_count) beside the immutable capture files, and must use the read-error versus decode-error split now in `CaptureStore.list`.
- **Columns** also carry `hub_binding` (opaque string, nullable) and `quoted_text` (third party, nullable) from the phone record; the server stores them verbatim, with `quoted_text` limited to 5,000 characters.
- **Owner decisions, 2026-11-23** are in the next section; they replace the "owner decision pending" note that was here.

## 5b. Owner decisions of 2026-11-23: what is built now, and the Gate 2 rule

**Built in Gate 1 (this branch):**
1. `hub_binding` (optional, non-secret) on every record. The app writes `<App Group>/Capture/pairing.json` (`{hub_binding, paired_at}`, nothing secret) when it pairs or launches paired (`HubSession.publishCaptureBinding`); the Share Extension reads it at save time and stamps the record. Null when unpaired (no marker). The value is the hub's normalised `host[:port]` (`CaptureHub.binding(for:)`) because the hub issues no stable id of its own yet; an address change therefore makes the app ask again, which is the safe direction. Missing/null/wrong-type values decode to nil. Earlier captures keep the Mac they were saved under after a re-pair (tested).
   *Gate 2 should replace the value with a hub-issued id returned by `/pair/claim`; the field is an opaque string so records already on phones stay valid (they simply count as a different binding and are asked about once).*
2. "Delete all captures" in the inbox menu, behind a confirmation dialog (`CaptureStore.deleteAll`, clears captures, quarantine and stranded tmp files, keeps the pairing marker).
3. The inbox is reachable without pairing. **Where the entry lives when unpaired:** `RootView` (`PermagentApp.swift`) adds `UnpairedCapturesEntry` to the bottom edge of the pairing screen with `safeAreaInset`; it reads "Captures on this iPhone" (or "N captures on this iPhone"), and opens the inbox in a sheet (Done to close) labelled "On this iPhone, not yet on your Mac". The pairing flow itself is untouched; once paired, captures stay on the Home card as before.
4. `quoted_text`: optional, third party and untrusted exactly like `shared_text`, never merged into `user_note`. The share sheet has a collapsed-by-default "Add a comment you saw" disclosure with one field (VoiceOver label "Comment you saw", expanded state announced by the disclosure, Dynamic Type via scaled fonts and a scrolling sheet) and the line "Permagent can't read comments in other apps"; the sheet never claims a comment was detected. The detail view shows it in its own "COMMENT YOU PASTED" card, apart from "YOUR NOTE" and "SHARED BY THE SOURCE APP". It travels to the hub as `quoted_text` and, in the future agent tool, only inside `untrusted_source_content`, framed with `frame_untrusted_text`.

**Gate 2 design: re-pair prompt and drain rule (nothing goes to a Mac silently).**
- Definitions: `current` = the hub binding the app is paired to now; a capture is *bound* when `hub_binding != null`, *unbound* when null (saved while unpaired). The drain runs only in the host app, only with the per-device token for `current`, never in the extension.
- **Drain rule.** Eligible without asking: bound captures whose `hub_binding == current`. Everything else is held: bound captures with a different binding ("earlier captures from another Mac"), and unbound captures ("saved before this phone was paired").
- **Prompt.** When the held set is non-empty after a pairing completes (and at each later launch while it stays non-empty and undecided), the app shows once per held group: **"Send N earlier captures to this Mac?"** with three buttons: **Send**, **Keep on phone**, **Delete**. The body names the Mac (its device name) and says where the captures were saved ("from your other Mac" or "saved before you paired"). Nothing is sent until Send is tapped; closing the prompt without a choice leaves them held.
  - **Send**: the group is re-bound to `current` in an app-owned `state/<key>.json` (the capture files themselves stay immutable) and becomes eligible; they drain with the usual retry rules.
  - **Keep on phone**: the group is marked `local_only` in app state. It stays in the inbox, labelled "On this iPhone only", is never drained, and is not asked about again unless the owner re-pairs to a different Mac (a new `current` re-opens the question for local-only captures only if the owner asks via the inbox menu "Send local captures to this Mac…").
  - **Delete**: the group is deleted after a second confirmation ("Delete N captures from this iPhone? This can't be undone."), through the same code as Delete all.
- **Null-binding captures** saved while unpaired go to the FIRST Mac paired, after exactly the same prompt (they are an "earlier captures" group like any other); they are not auto-sent when the first pairing completes. Captures saved after that pairing are bound and drain without asking.
- **Re-pair to the same Mac** (same binding): no prompt; bound captures drain as normal. A different address for the same Mac (e.g. a tailnet rename) looks like a new Mac and prompts; that is accepted until the hub issues a stable id.
- **Unpair / logout** (none exists today): if one is added it must clear the pairing marker (`setCurrentHubBinding(nil)`) so new captures are unbound, and must not delete captures.
- **Tests Gate 2 must add**: no network call before Send; Keep on phone never drains; Delete removes the group only; unbound group prompts at first pairing; bound-to-current drains without a prompt; a prompt dismissed without a choice holds the group; the drain never reads `quoted_text` as an instruction.

## 6. iOS inbox placement (item 5)

Decisions is the approval queue and there are already 6 tabs (`MainTabs`, `PermagentApp.swift`), so no seventh tab and no change to Decisions. Capture is reached the way To-dos is: a `CAPTURES` card on Home (`CapturesCard`, one added line in `HomeView.swift`) pushing `CaptureInboxView` (newest first). Unpaired: `RootView` shows `PairingView`, so the same inbox is reached from a bottom entry on the pairing screen (section 5b item 3).

## 7. Extension restrictions and design choices (item 8)

`APPLICATION_EXTENSION_API_ONLY=YES` on the extension target (compiler-proven extension safety; no `UIApplication`). Only `ShareViewController.swift` touches `NSExtensionContext`/`NSItemProvider`; each load is bounded by a 5 s timeout; cancellation maps to `cancelRequest(NSUserCancelledError)`. Activation rule is explicit (web URL x1, web page x1, text), not `TRUEPREDICATE`. Theme.swift/DesignPolicy/fonts are compiled into the extension (Watch precedent); one `#if !CAPTURE_EXTENSION` in `Theme.swift` keeps `AgentIdentity` (hence `APIClient`/token) out of the extension binary. Extension memory limit not exercised beyond a URL-sized payload.

## 8. Conflict list against the other iOS lines, and exact merge steps

Method: `git diff --name-only 921b4d334 -- ios scripts` vs `git diff --name-only HEAD...<branch> -- ios`, and (Opus review) `git merge-tree --write-tree` with and without the Capture commits.
- Files this branch touches that exist elsewhere: `project.yml`, the generated `project.pbxproj` and `Info.plist` (regenerate, never merge), `DesignPolicy.swift`, `HomeView.swift`, `PermagentApp.swift`, `Theme.swift`, `scripts/ios_build_number.sh`. New files (no conflict): `Capture/**`, `CaptureInboxView.swift`, `CaptureTests.swift`, `PermagentCaptureUITests/**`.
- **vs `integrate/flow-batch2-all-20261107` (F7/F8): that merge is NOT clean, with or without Capture.** `git merge-tree` shows the same 15 conflicted files either way (14 Rust/TypeScript files plus `HubWatchRelay.swift`); all of it predates Capture. Capture adds no conflict to it and edits none of that line's iOS files (`APIClient.swift`, `ChatStream.swift`, `HubWatchRelay.swift`, `Views.swift`, Watch files).
- **vs `feat/motion-apple-20261118`**: one textual conflict (the `PermagentTests` sources list in `project.yml`: keep BOTH `Capture/Core` + `CaptureShareModel` and `Shared/Motion.swift`). `Theme.swift`, `HomeView.swift`, `PermagentApp.swift` merge automatically. The merged tree then needs these steps to build (the motion branch deletes `PressableCard` in `39e940a8c` and moves `enum Motion` out of `Theme.swift`):
  1. `project.yml`, target `PermagentShare` sources: add `- path: Shared/Motion.swift`. `Theme.swift` on the motion line calls `.motion(Motion.enter, ...)`, and `Motion.swift` imports only SwiftUI, so the extension compiles with it. (Without this step the EXTENSION target fails to build.)
  2. `PressableCard` is no longer used by Capture (this branch uses `CapturePressStyle`), so the APP target does not break on its deletion.
  3. Optional cleanup: replace `CaptureMotion`, `CaptureShake`, `CapturePressStyle` with `Motion`, `ShakeEffect`, `PressableButtonStyle` (`.pressable`).
  4. `xcodegen generate`, then build both `Permagent` and `PermagentShare`; whichever branch lands second rebuilds both targets.
- `app/dogfood-next-20261119` has no iOS diff vs this branch's base.

## 9. What Instagram provides (item, spec 12.11)

NOT verified. It needs the owner's phone and Instagram login (`CAPTURE_OWNER_STEPS.md`, test 2). The parser is written for URL-only, URL + text, and text-only shares and never invents a caption. Record the real payload here after the device test.

## 10. Open questions for the owner

Answered 2026-11-23 and built or specified (section 5b): re-pairing (ask before sending), unpaired visibility, pasted comment text (separate untrusted field), Delete all. Still open:
1. Hub storage: OK to add a `captures` table + `/api/captures` (next free migration number) rather than reuse `inbox_files` (file-shaped) or notes (first-party text only)?
2. Direct extension upload: stay queue-only (recommended), or mint a `capture_only` device scope later?
3. Integration order for the F7/F8 and motion lines (F7/F8 already has 15 conflicts of its own; motion needs the steps in section 8).
4. Instagram: does a `research` note on a bare post link set the right expectation ("we only have the link")? The sheet currently says nothing about missing captions.
5. App Store: a share extension adds review surface (activation rule, privacy answers). Confirm the privacy nutrition label covers on-device-only storage in Gate 1.
6. Backups: the App Group container goes into device and iCloud backups. Acceptable, or exclude captures (`isExcludedFromBackup`)?
7. Archive (not just delete): Gate 2 or later? The queue-full message still says "open Permagent to clear some".
8. Default intent label: the chip says "Keep"; the owner spec says "Save for later". (Coordinator is asking.)
9. Which project receives `task` captures in Gate 4 (TODO above).
