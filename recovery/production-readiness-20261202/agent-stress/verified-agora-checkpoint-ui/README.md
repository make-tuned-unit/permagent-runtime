# Browser to local checkpoint UI proof

Run from the candidate worktree with the existing UI dependencies, Chrome, Anvil, and `solc` fixture directory available:

```sh
node recovery/production-readiness-20261202/agent-stress/verified-agora-checkpoint-ui.mjs
```

The standalone harness starts its own loopback Vite server on an available port, a disposable Anvil chain, and an isolated Playwright Chrome profile. It enters Agora in the actual `/ui/forum.html`, creates a founder group with the visible UI control, confirms that the public roster fields came from the browser's real IndexedDB record, and reloads to check that the group remains present. It compiles and deploys the repository `MeshCheckpoint.sol` contract locally, computes a salted leaf over that roster, and advances the publisher root on the ephemeral chain. It then enters the RPC URL, chain ID, contract, publisher, and witness through the visible checkpoint form.

The final run passed all three UI outcomes:

1. Current local group and revision 1 were accepted at Anvil's finalized block 100.
2. A witness with the wrong membership epoch was rejected by the local roster check.
3. A witness with revision 2 was rejected because the pinned publisher remained at revision 1.

`receipt.json` is the machine-readable run record. `success.png`, `wrong-epoch.png`, and `wrong-revision.png` show the visible result/error. The witness textarea is cleared before capture; only synthetic local pins remain visible. Browser requests to Vite's daemon proxy paths and every non-loopback host are aborted. The browser profile and Vite cache are removed by the harness after each run. No daemon, external RPC, public chain, owner browser profile, or real group data is used.

This is browser/UI wiring evidence for the local checkpoint reader. It does not validate a public chain, portable group credentials, offline admission, revocation propagation, or compute authorization.
