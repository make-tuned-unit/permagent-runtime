# Mesh policy checkpoint

The probe deploys a Solidity contract on a fresh local Anvil EVM. Two synthetic groups share a Merkle root. One member is active at revision one and revoked at revision two. A client checks the current revision using a private leaf, salt and sibling hash. The transactions contain only the expected revision, previous root and new root. The local chain disappears when the probe ends.

Install the Command Center dependencies for its pinned viem version. With Anvil on PATH and solc-js 0.8.30 available to Node, run the following command from the repository root. The final argument is an optional output receipt.

```sh
node docs/research/mesh-checkpoint/probe.mjs /tmp/mesh-checkpoint.json
```

Set `MESH_ANVIL` to an absolute binary path and `MESH_SOLC_MODULE` to an installed solc module directory to use tools from an isolated location. The script starts its own loopback node. It uses disposable development accounts.

A production client also needs a trusted publisher, revision finality policy, fresh and available off-chain witnesses, issuer rotation and recovery. A valid historical inclusion proof can only establish what the publisher committed at that historical revision.
