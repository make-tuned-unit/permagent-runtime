# iPhone 17e native acceptance

## Result

Passed on 2026-12-02 with the Xcode-built Debug simulator app at `/private/tmp/permagent-final-live-iphone-build/Build/Products/Debug-iphonesimulator/Permagent.app` (`ai.permagent.ios`, version 1.31.0) and the isolated candidate daemon SHA256 `41de1a4c7f273d14032fd332e1cf5cc2b91acadca6c21659e1e08f7347053a15`. The test used a newly created iPhone 17e simulator with a synthetic project and loopback-only daemon. That simulator was shut down and deleted after evidence capture; the owner's iPhone 18 Pro remained booted and untouched.

- The actual first-run Pairing screen appeared after splash dismissal. See [first-run screenshot](iphone-17e-first-run.png).
- A one-time claim URL was pasted through the native paste menu and submitted through the Pairing UI's Go action. The receipt confirms the entered URL shape locally without recording the claim; pairing UI input and device registration succeeded.
- The paired Home view reported the hub online and one In Flight goal. Tapping the visible count tile at `(288,259)` opened In Flight. The [paired Goals screenshot](iphone-17e-paired-goal.png) shows the exact synthetic goal title and `READY` state.
- The app was terminated and relaunched with `SIMCTL_CHILD_PERMAGENT_PAIR_URL` removed while the same fixture hub was still running. The app returned to In Flight and displayed the same goal in `READY`; this verifies pairing persistence across process restart in this simulator run.
- The sanitized [receipt](iphone-17e-pairing-goals.receipt.json) records before/after AX labels, exact state, UI input method, persistence result, daemon log hash, and no secret values.

The backend fixture created the project through its ordinary API, seeded lifecycle columns with a disposable goal and archived the seed, then created a non-dispatchable synthetic goal in `Ready` and read it back through `/api/goals/active`. The daemon's Seatbelt network scope allowed only loopback. No live account, external service, microphone, or owner device was used.

## Reproduction

Harness: [iphone-17e-pairing-goals-acceptance.py](iphone-17e-pairing-goals-acceptance.py). It requires explicit `--confirmed`, expects the already booted disposable simulator ID in `/private/tmp/permagent-dec02-live-simulator-id`, captures first-run and paired screenshots, and fails unless both the live and post-relaunch Goals views show a supported state. `--pairing-method debug-bootstrap` exists for diagnostics only and bypasses UI entry; this passing receipt uses `pairing_method: ui`.

An initial harness attempt on the fresh simulator failed at native launch because the app had not yet been installed. Installing the exact Xcode-built `.app` onto that disposable simulator and rerunning the same harness completed the full flow. The test simulator was removed afterward.
