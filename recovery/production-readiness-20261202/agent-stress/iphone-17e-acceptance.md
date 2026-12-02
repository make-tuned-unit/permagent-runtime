# iPhone 17e native acceptance

Captured 2026-12-02 UTC on the disposable “Permagent release QA 17e” simulator. All daemon/API work used a temporary profile, a synthetic project, and a Seatbelt policy limited to loopback. Candidate daemon SHA-256: `8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad`.

## Verified

- The temporary daemon started and the fixture created a disposable project, seeded the goal lifecycle columns, created a goal in `Ready`, and read it back from `GET /api/goals/active`.
- The installed Debug iOS app rendered the actual first-run Pairing screen after its splash completed. The stable capture is [iphone-17e-first-run.png](iphone-17e-first-run.png).
- After the Xcode simulator build linked its simulated entitlements, the actual Pairing form accepted the pasted claim URL (`claim_input_shape_valid=true`), the daemon listed the new device, and the app transitioned to MainTabs. The [paired Home capture](iphone-17e-paired-home.png) shows “Hub online,” an In Flight count of 1, and the synthetic goal event.
- The first unsigned Debug attempt did not persist pairing: the DEBUG launch hook reached the daemon, but the app logged `DEBUG re-pair failed (couldNotSave); keeping existing pairing`. This was before the Xcode simulator build linked its simulated entitlements.
- An earlier idb text-entry attempt left the Pairing field at its placeholder. The final successful UI attempt used Simulator pasteboard + the exact `Paste` menu item; it is preserved in [iphone-17e-pairing-ui-attempt.receipt.json](iphone-17e-pairing-ui-attempt.receipt.json).

## Not verified

- The normal Pairing UI flow and Home readback are proven, but the fixture did not complete a Goals card assertion or the no-pairing-environment restart check. The final debug-bootstrap run registered the device, then the harness did not reach a stable In Flight card state before its temporary daemon stopped.
- A separate manual geometric tap verified navigation: the Home active-goal AX button at frame `(202,203.67,172,110.67)` was tapped at its center `(288,259)`, and the screen changed to the In Flight header. The diagnostic screenshot was taken after the fixture daemon had stopped, so the visible “Couldn't load active goals” message is expected and is not evidence of a live API failure. See [navigation diagnostic](iphone-17e-navigation-diagnostic.json) and [offline Goals capture](iphone-17e-goals-offline-after-hub-stop.png).
- Because the candidate fixture tears down its daemon on exit, this offline navigation check cannot establish the active goal’s native screen readback. Keychain persistence across a process restart without a pairing environment also remains unverified.
- A separate manual ad-hoc signature copy installed but Simulator refused to launch it with ProcessExited / POSIX error 163. That copy was replaced by the Xcode build with simulated entitlements linked in Mach-O; the Xcode build launched and paired successfully.

## Device state and evidence

- The dedicated disposable 17e simulator was shut down and deleted after the final evidence capture to release resources. The owner’s iPhone 18 Pro simulator was not operated.
- A read-only `devicectl` search showed “iPhone 18 Pro” as connected, `reality=simulated`; no command targeted that device.
- The current sanitized runner output is [iphone-17e-pairing-goals.receipt.json](iphone-17e-pairing-goals.receipt.json); the successful normal UI pairing attempt is recorded separately. Receipts contain no claim code or bearer token.
- Reproduction harness: [iphone-17e-pairing-goals-acceptance.py](iphone-17e-pairing-goals-acceptance.py). Its `--pairing-method debug-bootstrap` mode uses the DEBUG-only `SIMCTL_CHILD_PERMAGENT_PAIR_URL` launch hook and is explicitly marked as bypassing Pairing UI input.
- The harness now waits for the live Home In Flight count, taps the observed AX-frame center, requires the active card while the same daemon is alive, and repeats the readback after relaunch with pairing environment removed. It records filtered before/after AX labels and frames on failure. This harness correction is not yet simulator-executed; no simulator or Xcode was used for it.
