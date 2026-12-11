# Verified agent group proof (offline research slice)

This first-party browser-compatible slice demonstrates owner-approved group
membership and proof of device-key control. It is not a public identity
service, chain integration, hardware attestation, or production security claim.
No listener or compute service is added here.

## Evidence flow

1. `generateDeviceKeyPair()` creates a P-256 ECDSA pair with a non-extractable
   private key. Owners/agents exchange public JWKs out of band; the importing
   operator computes and compares `fingerprintPublicJwk()` before pinning.
2. An owner signs an invitation with `createMembershipArtifacts()`. A
   separately pinned issuer signs the same claims and the owner signature.
   `verifyMembershipArtifacts()` checks imported artifacts against the exact
   locally selected public keys. It does not discover trust roots or claim a
   public issuer exists.
3. The verifier issues a one-use, expiring challenge bound to the audience,
   room, group, device, session, nonce, and both DTLS certificate fingerprints. The
   device signs `deviceChallengePayload()` and returns the challenge,
   invitation, issuer grant, and device proof as `VerifiedPeerEvidence`.
4. `verifyPeer()` consumes its local challenge even on failure, compares the
   complete received challenge to the locally issued copy, verifies both
   enrollment signatures and device proof, and checks the current local group
   roster, membership epoch, revocation flag, and scopes again after crypto
   verification finishes. It only returns an immutable, instance-minted
   `VerifiedAgentPresence` after all checks pass.
5. `isPresenceAuthorized()` and `isComputeAuthorized()` reject copied or
   caller-built result objects and recheck current key pins, expiry, membership
   epoch, active membership, scope, and exact audience/group/room/session/DTLS
   fingerprint binding. Presence and compute are separate decisions.

## Compute consent boundary (opt-in UI; no dispatcher)

Compute has two independent consent gates. The group owner may grant or
withdraw the `compute` eligibility scope for a member. This advances the
membership epoch and requires the member to import the newly signed package.
Separately, the holder of that member device must locally opt in. The device
signs that choice into each fresh room challenge; the proof is bound to the
group epoch and expires within 24 hours (or at membership expiry, whichever is
sooner). Local withdrawal disconnects the current verified room so its
session-bound proof is no longer accepted. Membership updates reset local
consent. Both gates are required by `isComputeAuthorized()`.

The UI labels owner eligibility, local opt-in, and actual contribution
separately. It currently reports that a device is not contributing because
there is no product worker or dispatcher. These controls do not enqueue work,
send user data, or authorize general execution. The MLX integration test is a
separate fixed, synthetic-only local fixture, not a production dispatch path.
There is still no remote compute endpoint or worker.

Validation included the generated-key verifier tests, the opt-in local MLX
fixture, and an isolated Chromium owner/member flow covering owner grant,
member package import, local opt-in, local withdrawal, and owner withdrawal.
The browser receipt is
[`evidence/compute-consent-browser.json`](evidence/compute-consent-browser.json).
The native WebKit path and complete expiry/revocation visual matrix are not
covered here.

The verifier API lives in
[`ui/command-center/src/services/verifiedAgentGroup.ts`](../../../ui/command-center/src/services/verifiedAgentGroup.ts).
The opt-in IndexedDB enrollment/trust store and explicit owner/issuer
fingerprint comparison live in
[`ui/command-center/src/services/verifiedAgentEnrollment.ts`](../../../ui/command-center/src/services/verifiedAgentEnrollment.ts).
The two-agent synthetic crypto tests are in
[`verifiedAgentGroup.test.ts`](../../../ui/command-center/src/services/verifiedAgentGroup.test.ts).
The text-only room client uses the live Mesh controller binding in
[`VerifiedRoomTextPanel.tsx`](../../../ui/command-center/src/components/world/forum/VerifiedRoomTextPanel.tsx)
and [`verifiedRoomText.ts`](../../../ui/command-center/src/components/world/forum/verifiedRoomText.ts).

## Trust and limits

- The verifier keeps challenges and replay state in bounded in-memory maps for
  the active room process; they expire and are never resumed across sessions.
  The room enrollment flow persists public pins, membership, and
  non-extractable private `CryptoKey` handles in local IndexedDB. Removing a
  member advances the epoch and revokes the matching device before room text
  remains authorized.
- Both peers must run local verification. A returned presence object is not a
  portable bearer credential; its `evidence` is the portable signed material
  that a separately configured verifier checks against its own pins.
- WebCrypto signatures prove control of the pinned keys. They do not prove
  hardware-backed storage. `assurance.hardwareAttested` is always `false`.
- The owner key is explicitly pinned. Recovery, passkeys, public issuer
  discovery/status, and key rotation are not implemented in this offline
  slice. The issuer key is not a public root; trust comes only from the
  operator's out-of-band pin.
- `isComputeAuthorized()` is a policy predicate for a caller, not a compute
  endpoint. No unauthenticated listener or remote execution path exists.
- Agora text uses a separate bounded session view. It rechecks the active
  verifier binding on each send/receive, limits each UTF-8 message to 2,000
  bytes, retains only the latest 100 entries for the same group/room/session,
  and sends plain strings over the verified room channel. It has no command or
  tool dispatch. Guest presence and movement remain available without text.

## Verification

Run from `ui/command-center`:

```sh
npx vitest run src/services/verifiedAgentGroup.test.ts src/components/world/forum/verifiedRoomText.test.ts
```

The tests use generated in-memory WebCrypto keys and synthetic group claims;
they perform no network, chain writes, room signaling, hardware attestation,
or compute dispatch.
