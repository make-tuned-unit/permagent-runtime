# Permagent Capture: what only the owner can do (Gate 1)

Written 2026-11-23. Everything below needs your Apple Developer account, your
iPhone or your Instagram login. None of it was attempted by the build agent:
no signing identity, keychain, certificate or provisioning profile was touched.

Branch: `feat/capture-ios-20261123` (worktree `/Users/j/Developer/permagent-capture-20261123`).
New identifiers introduced by the branch:

| Thing | Value |
|---|---|
| Share Extension bundle id | `ai.permagent.ios.share` |
| App Group | `group.ai.permagent.ios` |
| Team | `Z58XSBM78S` (Atlas Atlantic), same as the app |
| Keychain access group | none. The extension has no token and no Keychain access by design. |

## 1. Register the App Group and the extension id (developer.apple.com, about 5 minutes)

1. Sign in at https://developer.apple.com/account with the Atlas Atlantic team.
2. Certificates, Identifiers & Profiles, Identifiers, "+", **App Groups**:
   description "Permagent Capture", identifier `group.ai.permagent.ios`. Continue, Register.
3. Identifiers, open the existing **App ID `ai.permagent.ios`** (the iPhone app).
   Tick **App Groups**, Configure, select `group.ai.permagent.ios`, Save.
   (Confirm the change when it warns that profiles will be regenerated.)
4. Identifiers, "+", **App IDs**, App: bundle id **Explicit** `ai.permagent.ios.share`,
   description "Permagent Share Extension". Tick **App Groups**, Configure, select
   `group.ai.permagent.ios`, Continue, Register.

Automatic signing in Xcode can do steps 3 and 4 for you the first time you build
with the team selected (it registers the extension id and the group when your
account role allows it). If Xcode reports "Communication with Apple failed" or
"no profiles", do them by hand as above.

## 2. Build and install on your iPhone

```
cd ios/PermagentMobile
xcodegen generate
open PermagentMobile.xcodeproj
```

1. Scheme **Permagent**, destination your iPhone (cable or Wi-Fi), Release or Debug.
   Debug builds are `CODE_SIGNING_ALLOWED=NO` in `project.yml` (CI convention), so for
   a device choose **Release**, or in the target Signing & Capabilities tab turn
   signing on for Debug locally without committing the change.
2. Open Signing & Capabilities for BOTH targets **Permagent** and **PermagentShare**:
   Team = Atlas Atlantic, "Automatically manage signing" on, and the **App Groups**
   capability lists `group.ai.permagent.ios` ticked. Both must show the same group.
3. Run. Open Permagent once (so the shared container exists), then close it.

## 3. Make Permagent appear in the share sheet (once per phone)

1. Open Safari, any page, tap Share.
2. Scroll the app row to the end, tap **More**, find **Permagent** and switch it on
   (move it up the list if you like). New extensions are off until you do this.

## 4. Device test matrix (spec section 12; mark each pass/fail)

| # | Test | Expected |
|---|---|---|
| 1 | Safari page, Share, Permagent, Save | Sheet shows the site host and URL; "Saved" appears for under a second; you are back in Safari. Open Permagent, Home, **Captures**: the item is first. |
| 2 | Instagram post, Share (paper-plane), scroll the app row to More, Permagent, Save | You are back in Instagram. The capture shows the post URL. **Write down exactly what the sheet showed**: only a URL, or also text? Screenshot it. Never assume a caption exists. |
| 3 | Select text in Notes or Messages, Share, Permagent, Save | Capture kind is text; the original text is preserved. |
| 4 | Save with no note and the default intent | Intent is Save, nothing else happens. |
| 5 | Save with a note and intent Research | The capture shows your note and "RESEARCH". Nothing runs (Gate 1 has no agent). |
| 6 | Same URL twice with different notes | Two captures, both notes kept. |
| 7 | Airplane mode, Save, force-quit Permagent, reboot the phone, unlock, open Permagent | Capture still listed ("Saved on this iPhone"). |
| 8 | Lock the phone right after saving, unlock, open Permagent | Capture present (file protection is until-first-unlock). |
| 9 | Share with the **iPhone almost full** (optional) | Sheet says the iPhone is out of storage and offers Try again; never claims Saved. |
| 10 | VoiceOver on: share, Save | Announces "Saved to Permagent"; chips read "Research, selected". |
| 11 | Largest Dynamic Type; Reduce Motion on | Sheet scrolls, Save stays reachable; no shake or scale, only a fade. |
| 12 | Cancel | Returns to the source app, nothing saved. |

Item 2 is the only way to learn what Instagram really hands over; the result
belongs in `docs/orchestrator/CAPTURE_REPO_AUDIT.md` section 9.

## 5. Re-running the simulator UI tests (developers)

Debug builds are unsigned (`CODE_SIGNING_ALLOWED=NO`), so they carry no App Group
entitlement and the extension cannot write. The Capture UI tests therefore need an
ad-hoc signing override on the command line (nothing in the project changes):

```
cd ios/PermagentMobile && xcodegen generate
xcrun simctl uninstall <udid> ai.permagent.ios      # fresh store
xcodebuild -project PermagentMobile.xcodeproj -scheme PermagentCaptureUITests \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=- test
```

The unit-test scheme (`PermagentTests`) needs no override.

## 6. Decisions only you can make

See "Open questions for the owner" in `docs/orchestrator/CAPTURE_REPO_AUDIT.md`
(hub storage shape for Gate 2, unpaired visibility, integrating with the
F7/F8 and motion lines, App Store review of a share extension).
