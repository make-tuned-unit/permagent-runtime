// Starts a fresh loopback-only Anvil chain. Requires solc-js 0.8.30, Anvil and the Command Center's viem.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(import.meta.url);
const solc = require(process.env.MESH_SOLC_MODULE || "solc");
const uiRequire = createRequire(
  new URL("../../../ui/command-center/package.json", import.meta.url),
);
const {
  createPublicClient,
  createWalletClient,
  http,
  encodeAbiParameters,
  keccak256,
  zeroHash,
} = uiRequire("viem");
const { foundry } = uiRequire("viem/chains");
const file = "MeshCheckpoint.sol";
const source = await readFile(new URL(file, import.meta.url), "utf8");
const compiler = JSON.parse(
  solc.compile(
    JSON.stringify({
      language: "Solidity",
      sources: { [file]: { content: source } },
      settings: {
        outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } },
      },
    }),
  ),
);
assert.equal(
  compiler.errors?.filter((issue) => issue.severity === "error").length ?? 0,
  0,
);
const artifact = compiler.contracts[file].MeshCheckpoint;
const socket = createServer();
socket.listen(0, "127.0.0.1");
await once(socket, "listening");
const { port } = socket.address();
await new Promise((resolve) => socket.close(resolve));
const chainProcess = spawn(
  process.env.MESH_ANVIL || "anvil",
  ["--host", "127.0.0.1", "--port", String(port), "--silent"],
  { stdio: "ignore" },
);
const stopped = once(chainProcess, "exit");
const rpc = http("http://127.0.0.1:" + port, { retryCount: 0, timeout: 1500 });
const client = createPublicClient({ chain: foundry, transport: rpc });
const wallet = createWalletClient({ chain: foundry, transport: rpc });
try {
  let accounts;
  for (let i = 0; i < 80; i++) {
    try {
      accounts = await wallet.getAddresses();
      break;
    } catch (error) {
      if (i === 79) throw error;
      await delay(50);
    }
  }
  const [issuer, otherIssuer] = accounts;
  const deployment = await wallet.deployContract({
    account: issuer,
    abi: artifact.abi,
    bytecode: "0x" + artifact.evm.bytecode.object,
  });
  const deployed = await client.waitForTransactionReceipt({ hash: deployment });
  assert.equal(deployed.status, "success");
  const address = deployed.contractAddress;
  const contract = { address, abi: artifact.abi };
  // The fixture owner holds these witnesses. Neither manifest nor salt is sent to the chain.
  const freshSalt = () => "0x" + randomBytes(32).toString("hex");
  const saltA = freshSalt();
  const saltB = freshSalt();
  const memberId = "synthetic-test-member";
  const types = [
    { type: "uint256" },
    { type: "address" },
    { type: "address" },
    { type: "uint64" },
    { type: "bytes32" },
    { type: "string" },
  ];
  const leaf = (revision, salt, manifest) =>
    keccak256(
      encodeAbiParameters(types, [
        BigInt(foundry.id),
        address,
        issuer,
        revision,
        salt,
        manifest,
      ]),
    );
  const manifest = (epoch, state) =>
    JSON.stringify(["permagent-member-v1", memberId, epoch, state]);
  const pairRoot = (left, right) =>
    keccak256(
      encodeAbiParameters(
        [{ type: "bytes32" }, { type: "bytes32" }],
        [left, right],
      ),
    );
  const proofA = leaf(1n, freshSalt(), "synthetic second group policy");
  const proofB = leaf(2n, freshSalt(), "synthetic second group policy");
  const first = pairRoot(leaf(1n, saltA, manifest(1, "active")), proofA);
  const second = pairRoot(leaf(2n, saltB, manifest(2, "revoked")), proofB);
  const read = (owner) =>
    client.readContract({ ...contract, functionName: "latest", args: [owner] });
  const advance = async (account, args) => {
    const { request } = await client.simulateContract({
      ...contract,
      account,
      functionName: "advance",
      args,
    });
    const hash = await wallet.writeContract(request);
    assert.equal(
      (await client.waitForTransactionReceipt({ hash })).status,
      "success",
    );
  };
  await advance(issuer, [0n, zeroHash, first]);
  await assert.rejects(
    client.simulateContract({
      ...contract,
      account: issuer,
      functionName: "advance",
      args: [0n, zeroHash, second],
    }),
    /StaleCheckpoint/,
  );
  await advance(issuer, [1n, first, second]);
  await advance(otherIssuer, [0n, zeroHash, first]);
  const [revision, root] = await read(issuer);
  assert.equal(revision, 2n);
  assert.equal(
    root,
    pairRoot(leaf(revision, saltB, manifest(2, "revoked")), proofB),
  );
  assert.notEqual(
    root,
    pairRoot(leaf(revision, saltB, manifest(2, "active")), proofB),
  );
  assert.notEqual(
    root,
    pairRoot(leaf(1n, saltA, manifest(1, "active")), proofA),
  );
  assert.deepEqual(await read(otherIssuer), [1n, first]);
  const receipt = {
    environment: "ephemeral Anvil on loopback",
    chainId: foundry.id,
    solc: solc.version(),
    deployment: "success",
    checks: [
      "two committed policy revisions",
      "stale revision refused",
      "independent issuer namespace",
      "private revocation witness and sibling reproduce the latest batch root",
      "forged active membership fails against current root",
      "previous valid inclusion proof fails against latest revision",
    ],
    excludes: [
      "public deployment",
      "finality across nodes",
      "identity issuance",
      "private-data availability",
    ],
  };
  if (process.argv[2])
    await writeFile(process.argv[2], JSON.stringify(receipt, null, 2) + "\n");
  console.log(JSON.stringify(receipt));
} finally {
  chainProcess.kill("SIGTERM");
  await stopped;
}
