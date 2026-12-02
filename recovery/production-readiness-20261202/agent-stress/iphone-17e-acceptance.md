# iPhone 17e native acceptance

Captured 2026-12-02 UTC on the disposable “Permagent release QA 17e” simulator. All daemon/API work used a temporary profile, a synthetic project, and a Seatbelt policy limited to loopback. Candidate daemon SHA-256: `8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad`.

## Verified

- The temporary daemon started and the fixture created a disposable project, seeded the goal lifecycle columns, created a goal in `Ready`, and read it back from `GET /api/goals/active`.
- The installed Debug iOS app rendered the actual first-run Pairing screen after its splash completed. The stable capture is [iphone-17e-first-run.png](iphone-17e-first-run.png).
- With the unsigned Debug app, the DEBUG launch hook reached the daemon’s one-time claim route and the paired device appeared in the daemon registry. The app then logged `DEBUG re-pair failed (couldNotSave); keeping existing pairing`; it remained on the unpaired screen. The claim was accepted by the daemon, but the app did not persist its credential.
- A separate ordinary idb text-entry attempt left the Pairing field at its placeholder, so it did not exercise the claim exchange. It is recorded as an automation/input failure, not a product rejection.

## Not verified

- No successful on-screen pairing or paired Goals view was captured. There is no paired-screen screenshot.
- The parent supplied an ad-hoc-signed simulator copy with the app-group entitlement; `codesign --verify --deep --strict` passed and Simulator installed it. Simulator then refused to launch `ai.permagent.ios` with ProcessExited / POSIX error 163, before first-run UI or pairing could run.
- The next check needs an Xcode simulator build signed through its normal simulator entitlement/link steps. The parent is preparing that build. This test made no changes to the Mac app or an owner device.

## Device state and evidence

- The disposable 17e simulator was shut down after the signed-copy launch failure and remains available for the Xcode-signed rerun.
- A read-only `devicectl` search showed “iPhone 18 Pro” as connected, `reality=simulated`; no command targeted that device.
- The current sanitized run receipt is [iphone-17e-pairing-goals.receipt.json](iphone-17e-pairing-goals.receipt.json). It records the final signed-copy launch failure; it contains no claim code or bearer token.
- Reproduction harness: [iphone-17e-pairing-goals-acceptance.py](iphone-17e-pairing-goals-acceptance.py). Its `--pairing-method debug-bootstrap` mode uses the DEBUG-only `SIMCTL_CHILD_PERMAGENT_PAIR_URL` launch hook and is explicitly marked as bypassing Pairing UI input.
