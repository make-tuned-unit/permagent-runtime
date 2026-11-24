# Permagent computer-use audit, 2026-11-23

Scope: what the agent can do to a Mac's UI today, how safely, and how far that is from the state of the art. Phase 1 only: static reading plus offline tests. Nothing live was run (no mouse, keyboard, screen capture, AX read of a real window). Claims about runtime behaviour (latency, TCC attribution) are marked ESTIMATE or UNVERIFIED and are measurement targets for phase 2 (`COMPUTER_USE_LIVE_SUITE.md`).

Branch `feat/computer-use-tests-20261123` (base `3812e78f0`). Comparison source: `NUS_COMPANION_CAPABILITY_REVIEW_2026-11-23.md` (ideas studied, no code copied).

## 1. Architecture: four separate surfaces

Computer use in Permagent is not one system. The four surfaces differ sharply in safety.

| Surface | Code | Grounding | Acts via | Gated by |
|---|---|---|---|---|
| Desktop Control (native apps) | `crates/goose/src/agents/platform_extensions/desktop/{mod,macos,tree}.rs` | macOS AX tree, stable refs `e0..eN` | `AXUIElementPerformAction(AXPress)`, `AXUIElementSetAttributeValue(AXValue)` | `DESKTOP_CONTROL_ENABLED` (default off, re-checked every call), TCC Accessibility, tool annotations (destructive/open-world) |
| In-app browser | `platform_extensions/browser.rs` + `ui/desktop/src-tauri/src/browser.rs` + `browser_grounding.js`; daemon routes `crates/goose-server/src/routes/{browser_act,browser_content}.rs` | DOM snapshot of interactive elements, `data-permagent-ref` + snapshot generation stamp | JS in the child WKWebView (click, type, select) | tool annotations, http(s)-only guard, control-plane URL guard, SSRF guard, daemon token + F1 bridge credential |
| Peekaboo passthrough | `crates/goose-mcp/src/computercontroller/mod.rs` (`computer_control`), `peekaboo/mod.rs` | screenshots (`see --annotate`), element ids, `--coords` | Peekaboo CLI: click, type, press, hotkey, paste, scroll, drag, swipe, move, app, window, menu, dock, dialog, clipboard | NOTHING specific (see G2). Plus `automation_script` (osascript/shell/ruby) in the same server |
| App Conductor / App Perception | `platform_extensions/{app_conductor,app_perception}.rs` | n/a | n/a | These are NOT OS computer use. They drive and read Permagent's own tabs through the event bus (`navigate_app`, `app_action`, `open_item`, `copy_to_clipboard`) and read its local data (`observe_app`). Included in the audit for completeness; low risk, read-only or UI-event-only |

`ui/desktop/src-tauri/src` has no mouse/keyboard/screen-capture code of its own. `routes/desktop_control.rs` is presence and wake (`open -a Permagent`), not control. `accessibility.rs` only reads the user's Reduce Transparency preference. The only ScreenCaptureKit code is the system-audio helper (`audiocap`), audio only. There is no in-process screen-capture path for the agent: pixel perception exists only through Peekaboo.

The bridge between the agent and the in-app browser is loopback HTTP (`PERMAGENT_CONTROL_PLANE_PORT`, default 3001) authenticated with the daemon bearer token and, new in F1, a per-start bridge credential header (`security::bridge_credential`). `bridge_post` presents the credential when it can find one and falls back to the master token. A proxied request also arrives from loopback, so the token, not the peer address, is the proof. This is sound.

Where approval lives: tools carry annotations (`desktop_click`/`desktop_type`: read_only=false, destructive=true, open_world=true; `act_on_page` declared write). The permission inspector (`crates/goose/src/permission/permission_inspector.rs`) routes by tool NAME and mode. `gate_classifier.rs` (the `action_class` to `risk_policy` tier seam, unknown fails closed to Tier 2) maps SUPERVISED CLAUDE CODE session gates (`Read/Write/Bash/...`). It never sees a desktop action.

## 2. Every action the agent can take

Native (Desktop Control), 5 tools:

| Capability | Today | Notes |
|---|---|---|
| status / list apps / snapshot tree | `desktop_status`, `desktop_apps`, `desktop_tree` | tree depth 12 (max 25), 400 elements (max 2000), raw node cap 5000, values truncated at 200 chars |
| click | `desktop_click` = `AXPress` only | left click on pressable elements. No right/double/middle click, no click-at-coordinate |
| type | `desktop_type` = set `AXValue` | REPLACES the whole field; no keystrokes, caret, selection, IME; no read-back |
| keys / chords | none | no Cmd-S, Return, Tab, Esc |
| scroll | none | |
| drag | none | |
| open app / file | none (Peekaboo `app`, `open`, osascript can) | |
| menu | none on desktop path (Peekaboo `menu`) | AX menu-bar items appear in the tree as `AXMenuBarItem/AXMenuItem` only if the tree walk reaches them: the walk starts from `AXWindows`, so the app menu bar is NOT included |
| focus / raise | none | `AXRaise` is shown as an action string but `desktop_click` requires `AXPress` |
| wait / settle | none | the result text tells the model to re-snapshot |

In-app browser: `open_website`, `read_browser_content`, `get_page_snapshot`, `act_on_page` (click, type, select by ref), `read_webpage` (server-side fetch with SSRF guard), `wake_desktop_app`. No scroll, key, hover, drag, file upload, tab management.

Peekaboo (`computer_control`): the full set (see, image, click, type, press, hotkey, paste, scroll, drag, swipe, move, app, window, list, menu, menubar, dock, dialog, clipboard, space, open, permissions). It is the only surface with the complete action vocabulary and the only one with pixels.

## 3. How targets are found

- Native: AX roles and titles/descriptions/values from the live tree, filtered to interactive roles (+ pressable + focused) or content. Targeting is BY REF ONLY. There is no "find the Save button" query; the model reads the text tree and picks a ref. Frames are rendered as `(x,y wxh)` but nothing uses them. No OCR (`reader/vision_ocr.rs` exists elsewhere and is not wired in), no screenshot, no coordinates.
- Browser: DOM, interactive selector list, accessible name by aria-label > aria-labelledby > label > text > placeholder > alt > value > title; max 150 refs, select options bounded.
- Element identity at action time (native): path of child indices + role (+ title if present). Weakness G7.

## 4. Verification after acting

- Native: none. `desktop_click` returns "Pressed eN. The UI may have changed". `AXPress` returning success only means the call was accepted, not that anything happened. `desktop_type` does not read the value back. The model is told to take a fresh snapshot.
- Browser: good. `act_on_page` returns a FRESH snapshot, enforces a snapshot generation so a ref from a superseded snapshot fails loudly, and a failed act is never reported as success (regression tests exist). This is the model the native path should follow.
- Offline logic now exists for the native path (`desktop/settle.rs`: fingerprint, quiet-window settle tracker, `verify(before, after, expectation)`), tested, NOT yet wired.

## 5. Error recovery

Native: stale snapshot (path out of range, role/title mismatch) refuses with a clear "take a fresh snapshot" message; AX error codes are translated (permission, timeout, invalid element, action unsupported); every platform call is wrapped in `catch_unwind` + `objc2::exception::catch`; AX messaging timeout 1.5 s so a hung app cannot wedge the tool. Missing: retry/backoff on `kAXErrorCannotComplete`, recovery when the target app has no windows, or when the element moved but still exists (re-find by label). Browser: structured errors, generation mismatch recovery, no-tab / no-listener honesty (`events::has_listeners`).

## 6. Focus and foreground handling

None on the native path. `AXPress` and `AXValue` set work without the app being frontmost, which is convenient and also means the agent can act on a background app without the owner noticing. Nothing records or restores the user's frontmost app, nothing verifies the target app/window before an action, and `desktop_tree` snapshots EVERY window of the chosen app (including the owner's other documents). Peekaboo input events go to whatever is frontmost unless `--app` is passed. For a tool that will later gain keystrokes, a pre-event focus guard is mandatory (Nūs's focus-guard idea is a different thing: a "keep me off Reels" tab closer. The relevant Nūs idea is its settle-wait and consent patterns). See P2.

## 7. Multi-display and Retina scaling

The AX path is entirely in global POINTS (top-left origin of the primary display, y down, negative offsets for displays left/above), so Retina does not arise and there is no scaling bug today. It also means the code has no display awareness: frames are rendered but never validated against displays, offscreen/minimized/other-Space windows are not distinguished, and there is no coordinate path at all. Peekaboo handles its own scaling (unverified; its `--coords` contract is the model's responsibility). Phase 1 added the pure math a pixel path needs (`desktop/geometry.rs`: display lookup including shared edges and negative origins, point/pixel conversion at scale, model-screenshot downscale and inverse, AppKit-to-AX origin flip, visible-fraction and click-target for frames straddling displays), with tests. Unwired.

## 8. Safety

Approval gates for consequential actions. Today every `desktop_click` has the same static annotation, so under Approve/SmartApprove every press prompts (including "Bold") and under Auto mode none do, even "Send" or "Empty Trash". There is no content-aware classification. Phase 1 added `desktop/consequence.rs`: token-based classifier over label/description/enclosing sheet title returning `desktop_purchase | desktop_delete | desktop_send | desktop_submit | desktop_system` (precedence purchase > delete > send > submit), plus key-chord classes (Cmd-Q, Cmd-Delete, Cmd-Shift-Return). Classes are deliberately unseeded in `risk_policy`, so `tier_for_action_class` resolves them to Tier 2 (fail closed), same pattern as `cc_unclassified`. NOT wired into the inspector (G1).

Sensitive fields. Before this phase:
- BUG (fixed): native password fields were not recognised. The code tested role `AXSecureTextField`, but macOS reports password fields as role `AXTextField` with SUBROLE `AXSecureTextField` (also Safari `<input type=password>`). Result: `desktop_type` into a real password box was allowed, and the field was not marked redacted by the role path (the value read is normally bullets or empty, so the leak risk was low; the typing risk was real).
- BUG (fixed): the in-app browser masked password VALUES on read but let the agent TYPE into `<input type=password>`; and had no notion of card/CVC/OTP fields.
- GAP (fixed for names): a plain text field styled as a password (or named PIN/CVV/card number/SSN/OTP) had no protection on either path. Now refused by label on both native and browser paths (token-based, so "Spinning"/"Pinterest" do not trip). Limits: AppKit often labels a field via a sibling `AXStaticText` (`AXTitleUIElement`) rather than its own title; the heuristic reads only the field's own title/description, so such fields are still missed on the native path (G3b).

Prompt injection from on-screen text. `security/untrusted_content.rs` frames tool results of untrusted origin as quoted data (every line `> `-prefixed, so embedded text cannot forge the end marker). The browser tools were already in its list. `desktop_tree` and `computer_control` were NOT: other apps' labels and document text (mail bodies, web pages in Safari, chat messages) entered the conversation with the user's authority. Fixed (added both, flat and `__`-prefixed). Residual risk: the framing is advice to the model, not enforcement. Enforcement is the approval gate, which is why G1 matters more than any prompt wording.

Other exposures:
- No app deny-list. `desktop_tree` will snapshot any running app by name or pid: password managers, Messages, Mail, banking sessions. Combined with G1 this is the largest blast radius on the native path.
- Peekaboo/`automation_script` (G2) can do anything the above prevents.

## 9. Permissions UX

- `desktop_status` (always available) reports platform, flag and `AXIsProcessTrusted`, and says where to grant it. Good diagnostics, text only.
- No in-app onboarding, no `AXIsProcessTrustedWithOptions(prompt)` flow, no deep link to the Accessibility pane, no re-check/observer when the user toggles it, no Screen Recording status or request. `Info.plist` has no screen-capture usage string (not needed by AX; needed when a pixel path exists).
- UNVERIFIED: the message claims "the permission attaches to the app bundle, covering the bundled daemon". The daemon runs under launchd as its own executable (`daemon.rs`); TCC attributes AX trust to the responsible binary path. If the daemon is a separate signed binary it may need its own grant. Phase 2 must test this with the real install, not assume.
- Because grants are sticky, phase 2 should use a dedicated runner host and revoke afterwards.

## 10. Latency (ESTIMATES, measure in phase 2)

- `desktop_tree`: 11 AX IPC calls per node (role, subrole, title, description, value, enabled, focused, position, size, actions, children). At a typical 0.1 to 1 ms per call for a responsive app: a 400-element snapshot about 0.5 to 4 s, the 5000-node cap about 5 to 30 s, and a hung app costs 1.5 s per call (the messaging timeout) before the walk gives up on that node. The walk is blocking and eager: no targeted query (focused element, element at point, subtree by ref).
- Action: one AX call, about 1 to 20 ms, followed by a mandatory re-snapshot round trip (model call + tree walk), so the per-step cost is dominated by the model and the tree walk, not the action.
- Browser: snapshot and act are one evaluate round trip each (about 20 to 200 ms plus the 20 s tool timeout ceiling).
- Reference: Anthropic/OpenAI computer-use loops are screenshot-bound (about 1 to 3 s of model latency per step); an AX-first loop can beat them when the tree is small and lose when it is large.

## 11. Versus the state of the art

| | Anthropic computer use | OpenAI CUA / Operator | OSWorld-style agents | Nūs Hands | Permagent today |
|---|---|---|---|---|---|
| Perception | screenshot (+ zoom action) | screenshot | screenshot and/or a11y tree, Set-of-Marks | screenshot (+ UIA tree on Windows) | AX tree text only (Peekaboo for pixels, ungated) |
| Actions | click (L/R/M/double/triple), drag, move, scroll, type, key, hold_key, wait | click, scroll, type, keypress, drag, wait | pyautogui: full | click, type, press, drag, scroll, open_app, open_file | press, set-value (+ browser click/type/select) |
| Verify | next screenshot | next screenshot | next observation | settle-wait then look again | none native; fresh snapshot in browser |
| Safety | harness-defined; documented guidance on prompt injection, confirm before consequential acts | pending safety checks the client must acknowledge; hands the wheel to the user for logins/payments | none (benchmark) | consent card rules, firm cards for money, name-based sensitive-field filter in code | permission inspector by tool name, secure fields refused, untrusted-content framing; no content-aware gate yet |
| Grounding robustness | any app, but pixel-accuracy dependent | same | best with hybrid | bbox fallback for sparse trees | exact where AX is rich, blind where it is not |

Permagent's genuine lead: element-grounded, on-device, no screenshot leaves the machine, stale-ref refusal, and a real consent system. Its genuine deficit: a five-tool action vocabulary, no verify, and a gate that cannot tell Send from Bold.

## 12. Bugs found and fixed in phase 1

See the commit list in the report; summary:
1. Native secure-field detection missed the real macOS shape (role `AXTextField` + subrole `AXSecureTextField`).
2. Native fields named like secrets (fake password box, card number, CVV, SSN, OTP) were typeable.
3. Browser `act_on_page` could type into `<input type=password>` and card/OTP fields (and `select` could set them).
4. `desktop_tree` and `computer_control` results were not framed as untrusted data.

## 13. Gaps ranked by impact

| Rank | Gap | Why it ranks here | Size | Status |
|---|---|---|---|---|
| G1 | No content-aware approval gating for GUI actions | the only enforcement against injection and mistakes; today Auto mode presses "Delete"/"Send" unprompted and Approve mode prompts on "Bold" | S-M | classifier built and tested (`consequence.rs`); wire it as a pre-dispatch inspector that emits `action_class` to the existing tier lookup; seed tiers; add `adv-03` as the acceptance test |
| G2 | Peekaboo `computer_control` and `automation_script` are an ungated side door | full action set, pixel perception, auto-installs via Homebrew, no flag, no annotations, no sensitive-field or focus handling; defeats every other control | S-M | open. Put behind `DESKTOP_CONTROL_ENABLED`, annotate destructive/open-world, remove brew auto-install from the agent path, route through the same classifier |
| G3 | No app deny-list, no window scoping, no focus guard | `desktop_tree` reads every window of any app (password managers, mail); future keystrokes need a pre-event guard | M | open. P1 window filter on `desktop_tree`; P2 pure focus-guard function (frontmost pid/bundle + window title/path/URL); deny-list config; G3b read `AXTitleUIElement` labels |
| G4 | Minimal action vocabulary | blocks 13 of the 22 live tasks: no keys/chords, menu bar, scroll, drag, right/double click, open app/file, raise/focus | L | open, plan below |
| G5 | No post-action verify or settle-wait | press success is not effect; the Nūs loop (act, wait for settle, look again) is what makes it reliable | M | logic built and tested (`settle.rs`); wire into click/type: read-back of `AXValue`, bounded poll, return a diff |
| G6 | No pixel fallback | Electron/Canvas/game/PDF content with sparse AX is invisible; Anthropic/OpenAI/OSWorld all have it | L | math built (`geometry.rs`); needs window-scoped ScreenCaptureKit capture (opt-in, indicator, downscale) and coordinate click; privacy design from the Nūs review (R1) applies |
| G7 | Weak element identity | path + role + title: two "OK" buttons, or an inserted sibling, can re-aim at a different element with the same role/title | S | open. Also store `AXIdentifier`, value hash, frame; refuse on ambiguity; `matching.rs` (tested) can re-find by label |
| G8 | Eager, slow tree walk, no targeted queries | 11 IPC calls per node; no focused-element, subtree, element-at-point; menu bar not reachable | M | open |
| G9 | Permissions UX | text diagnostics only, TCC attribution for the launchd daemon UNVERIFIED, no Screen Recording flow | M | open; verify attribution first |
| G10 | Typing semantics | `AXValue` set replaces everything, fires no key events (some Electron/web fields ignore it), no caret/selection insert, no undo grouping, no read-back | M | open; pair with G4 keys and G5 read-back |

Phase-2 prerequisites (must land before any live run that sends keys): P1 window-scoped capture (G3), P2 focus-guard pure function and proxy (G3), P3 G1 wiring so `adv-03` is meaningful.

## 14. Plan for the larger gaps (ranked, not implemented)

1. G1 wiring (S-M, 1 day). Pre-dispatch hook for `desktop_click`: look up the locator's label/description and enclosing sheet title in the stored snapshot (needs the window/sheet title kept in `Locator`), call `consequence::classify_press`, and when a class is returned raise a `risk_gate` decision (`action_class`) through the Decision Inbox seam instead of relying on the static annotation. Seed `risk_policy` rows only after the owner picks tiers; until then Tier 2. Add a "clean press" fast path so reversible presses stay frictionless.
2. G2 containment (S-M). Gate Peekaboo behind the same flag, annotate, remove `auto_install_peekaboo` from the agent path (install becomes an owner action in Settings), classify `command` strings (`click`, `type`, `hotkey`, `drag` need the guard; `see`, `list`, `permissions` do not).
3. G3 scoping (M). `desktop_tree(app, window?)` filter, `deny_apps` config defaulting to password managers/keychain/banking/messages, `focus_guard(expected) -> Result<(), Refusal>` pure function in `desktop/` with a macOS probe, enforced in one place that every event passes through.
4. G4 primitives in order of live-suite demand: `desktop_key` (chords through `CGEventPostToPid`, guarded, classified by `classify_key_chord`), `desktop_menu` (walk `AXMenuBar`, press by path), `desktop_scroll` (`AXScrollToVisible` first, wheel events second), `desktop_open` (`NSWorkspace`, deny executables), `desktop_drag` (coordinates, needs G6 math), `desktop_wait`/settle (G5).
5. G5/G10 together: after `desktop_type`, re-read `AXValue` and report mismatch; after `desktop_click`, poll `settle::fingerprint` every 100 ms up to 2 s, return "changed/unchanged" and the new element count; optional `expect` argument mapped to `settle::Expect`.
6. G6 last: only after G1 to G5, because screenshots add cloud egress. Opt-in per task, single-window capture, visible indicator, downscale (`geometry::model_downscale`), same sensitive-field filter before upload, local-model option.
7. G7/G8 as opportunistic hardening alongside the above.
