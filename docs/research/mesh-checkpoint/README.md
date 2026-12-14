# Mesh policy checkpoint

The contract stores one revision and a batch Merkle root per publisher address. The historical probe deploys it on a fresh local Anvil EVM and demonstrates stale revision refusal and private salted membership proofs. Its publisher transactions contain only the expected revision, previous root, and new root; the local chain disappears when the probe ends. The probe is a contract demonstration, not the product UI verifier.

Install the Command Center dependencies for its pinned viem version. With Anvil on PATH and solc-js 0.8.30 available to Node, run the following command from the repository root. The final argument is an optional output receipt.

```sh
node docs/research/mesh-checkpoint/probe.mjs /tmp/mesh-checkpoint.json
```

Set `MESH_ANVIL` to an absolute binary path and `MESH_SOLC_MODULE` to an installed solc module directory to use tools from an isolated location. The script starts its own loopback node. It uses disposable development accounts.

A production client also needs a trusted publisher, revision finality policy, fresh and available off-chain witnesses, issuer rotation and recovery. A valid historical inclusion proof can only establish what the publisher committed at that historical revision.

## Owner-facing read-only verifier

The Agora group enrollment panel exposes **Verified groups → Blockchain checkpoint** to the locally stored group owner. The owner enters a loopback RPC URL, chain ID, checkpoint contract address, and publisher address as explicit local trust pins, then imports a private inclusion witness. The witness schema is `permagent-mesh-policy-witness-v1` and accepts only `protocol`, `groupId`, `membershipEpoch`, `revision`, `salt`, and up to 32 ordered `{side, hash}` siblings. Extra fields—including RPC URLs and trust pins—are rejected.

The browser builds a canonical private manifest from the current roster (sorted by device key, including owner/issuer identifiers, scopes, expiry, and revocation status) plus the current group epoch. It hashes the preimage

```text
keccak256(abi.encode(uint256 chainId, address contract, address publisher,
                     uint64 revision, bytes32 salt, string canonicalManifest))
```

and folds the ordered sibling path with `keccak256(abi.encode(bytes32, bytes32))`. The preimage, salt, manifest, and path stay in the browser. The verifier sends read-only `eth_chainId`, finalized-block, code, and `latest(publisher)` reads to a validated `http://localhost`, `http://127.0.0.1`, or `http://[::1]` endpoint. It pins all reads to the finalized block, checks chain ID and contract code, requires the current witness revision and root to match, then rechecks finalized height and that block's hash. Unsupported finality, absent code, stale revision, wrong pins, changed height/hash, or a mismatched witness fail closed. The service has no wallet, ABI write, transaction, or imported RPC selection.

This confirms only that this exact local roster snapshot was committed under the owner's entered local pins at the observed finalized revision. It does **not** provide offline admission, room revocation freshness, member credential issuance, or compute authorization; Agora's live owner-roster challenge remains required. This implementation is loopback-only and does not select or contact public chains.

The product verifier's Anvil E2E deploys the contract locally, commits one synthetic salted leaf, verifies it through `verifyMeshPolicyCheckpoint()` using the actual viem RPC reader and finalized tag, and checks wrong chain/contract/publisher, changed roster epoch, and stale revision failures. Since Anvil has no consensus finality, the fixture uses `--slots-in-an-epoch 1` and mines a bounded local finality window before the successful finalized-tag read. Its receipt is
[`evidence/product-verifier-anvil.json`](evidence/product-verifier-anvil.json).

Run the pure verifier tests and the local E2E from `ui/command-center` with Anvil and solc-js already installed locally:

```sh
./node_modules/.bin/vitest run src/services/meshCheckpoint.test.ts --maxWorkers=1 --minWorkers=1
RUN_MESH_CHECKPOINT_ANVIL=1 \
MESH_ANVIL=/path/to/anvil \
MESH_SOLC_MODULE=/path/to/node_modules/solc \
MESH_CHECKPOINT_RECEIPT=../../docs/research/mesh-checkpoint/evidence/product-verifier-anvil.json \
  ./node_modules/.bin/vitest run src/services/meshCheckpoint.anvil.integration.test.ts --maxWorkers=1 --minWorkers=1
```
