# Native desktop bundle acceptance — 2026-12-02 v1

## Result

The fresh APFS-cloned, locally ad-hoc-sealed debug bundle passes the unmodified strict bundle loader verifier, and the packaged daemon passes fresh and upgrade pairing fixtures. The actual Tauri shell process starts from the clone against an isolated loopback daemon/profile. The synthetic page is reachable locally, but its content was **not** read through the product browser bridge: both normal browser endpoints return `503` because no frontend `/events` listener is attached. CUA could not inspect or operate the native window, and process-scoped Accessibility inspection found no browser controls to drive.

## What ran

- A debug-only review bundle was built with `PERMAGENT_REVIEW_ROOT=/private/tmp/permagent-native-review-20261202/record-qa-runtime`, `PERMAGENT_REVIEW_PORT=31873`, and the matching native `VITE_DAEMON_URL=http://127.0.0.1:31873`. The build-time validator requires the Rust target and Vite endpoint to match. The emitted native JS has `http://127.0.0.1:31873` and no `http://127.0.0.1:3001`; the packaged CSP permits HTTP and WebSocket connections on 31873. The separate `/ui/` browser resource intentionally keeps its normal browser default.
- The debug bundle used the dedicated identifier `ai.permagent.record-review-20261007`. The review target does not spawn a daemon; I launched the bundled `permagentd agent --host 127.0.0.1 --port 31873` explicitly with `HOME`, `TMPDIR`, and `PERMAGENT_PATH_ROOT` pointed into the disposable review profile. The shell executable (PID 33205) was launched from the cloned `.app`; the manually started bundled daemon (PID 33120) listened on 31873 with loopback-only network rules. `permagent-app` logged `daemon ready`; the daemon returned `200 text/plain` from `/status`.
- The synthetic page at `http://127.0.0.1:31874/` returned HTTP 200 to a local HTTP probe and contained only the marker `NATIVE-READ-20261202` plus synthetic text.
- Authenticated `POST /api/browser/navigate` and `POST /api/browser/content/read` to the review daemon each returned HTTP 503 with an empty body. The source route returns this status when no desktop UI listener is attached. The API credential was read from the disposable profile and is not included here.
- CUA returned `Sky Computer Use native pipe startup failed` and `The browser access host is unavailable`. Process-scoped macOS Accessibility APIs identified the review process and its 1280×800 window, but exposed no usable web-area controls. No global keyboard or mouse input was sent. Thus native startup is evidenced; visible page rendering and product-bridge extraction remain unverified.

## Bundle gates

- `verify-bundle-loader.py` — **passed** after the final daemon refresh; `codesign --verify --deep --strict` passed.
- `verify_bundle_pairing.py` — **passed** on the refreshed clone for both fresh pairing and upgrade from `/Applications/Permagent.app`. The helper verifies bundled `/ui/` entry assets, one-time claim behavior, and saved synthetic project readback after daemon relaunch; it does not exercise the Tauri UI.
- The daemon refresh used the existing `copy-sidecar.sh` helper with the final source daemon (`bf2a2f9c8a6b36cea455b099d0377ccde9842ae51a7a41070d2d510eba116f51`), then copied the helper-staged daemon and matching libraries into the disposable clone. This was a sidecar refresh; no second full Tauri build was needed.

## Seal and limits

The unsigned debug review bundle was APFS-cloned with `cp -cR` to `/private/tmp/permagent-native-review-20261202/final/Permagent.app`; that clone was sealed with ad-hoc identity because strict verification requires a valid seal. Afterward the final daemon and matching libraries were refreshed in the clone and it was resealed/reverified. This is **not** Developer ID signing, notarization, an installed release, or a distribution claim. The operator's installed app and its daemon on port 3001 were not launched, contacted, or modified. No user profile was used. The shell sandbox denied external network access; its updater check failed offline as expected. WebKit's attempts to create review-ID cache directories outside the dedicated profile were denied by the sandbox.

The remaining acceptance step is to use a functioning native UI automation session (or a focused WKWebView harness using the embedded native frontend and real `get_page_content` command) to navigate the normal Browser panel to the synthetic page and observe the returned marker through the product bridge. Until then, do not treat native browser reading as proven by this receipt.
