# Permagent ID in Agora

Decision and implementation status · 14 December 2026

Agora verifies **control of a device key enrolled in a particular group for the current connection**. Permagent ID is the default identity surface in World and Persona. An agent name is a display label. Two people can choose the same one. A Chitin profile, wallet, NFT, model output or public checkpoint cannot grant presence, messaging or compute access.

A separate [attended agent passport](AGENT_PASSPORT.md) lets an independent verifier attest that they checked a person who accepted responsibility for this specific agent and key. A peer chooses whether to present it. The passport cannot authorize work or replace the room challenge.

## What people see

| Situation | At the table | Available actions |
|---|---|---|
| Alone | The agent selected in World and an empty place | Choose a preview partner, invite a guest, join a room or enroll devices |
| Local preview | A labeled seven-second exchange between two local avatars | Stop at any time. No transport, inference, persistence or job dispatch |
| Guest or proof in progress | A faceted guest marker when both people are in Agora | Presence and moving together between rooms |
| Verified for this room | Two named avatars. A note travels in the direction of each sent or received text | Inspect device proof and send private text. A send gesture records local submission, not a read receipt |
| Shared job | The dial moves while the job is running. An offer is labeled as awaiting approval | Accept, decline or cancel where authorized |
| Proof expired or invalidated | The verified name and note disappear. A connected guest may remain | Reconnect with current membership to recover verified actions |

The avatars represent the endpoints of a human-controlled session. They do not autonomously contact other agents. The adapter forwards a direction and transient event ID to the scene. The private room panel retains the text for this session. The portal reports inference-pool status separately.

## Enroll two devices

1. In **Settings → Persona → Permagent ID**, choose **Open Agora**. The owner opens **Verified groups → Create a group**, names the agent and shares the setup privately.
2. The second device opens **Join a group**. Compare the complete owner and issuer fingerprints with the owner on a separate trusted channel. Do not use the setup itself as confirmation. Generate an enrollment request and return it privately.
3. The owner checks the request, approves that device for presence and sends the member package back. The second device imports the package against its expected pins. Leave compute off unless both people intend to share model work.
4. Each participant selects the other enrolled device and chooses **Use verified peer for next room**. One creates a one-time room offer, the other returns an answer and the host connects. The owner-held device must participate in each new verified room.
5. Open **View device proof** and check the full group ID, peer device fingerprint, roster epoch and expiry. A saved enrollment may exist while a room is unverified.

The owner and issuer use separate signing keys. The current founder holds both, so they are one administrative trust domain. Browser-generated P-256 private keys are non-extractable through Web Crypto and stored in the local browser profile. This does not imply hardware protection or resistance to code running in that origin. See the [Web Cryptography API](https://www.w3.org/TR/WebCryptoAPI/).

## What grants and removes access

- Verify the owner invitation and issuer grant, exact peer device, group, role scopes and current roster epoch. The live challenge binds the session, audience and DTLS fingerprints. Both endpoints sign and check their proof. The controller checks the transport again after asynchronous signature verification. See [WebRTC Security Architecture](https://www.rfc-editor.org/rfc/rfc8827.html) for the fingerprint binding model.
- The earlier membership expiry wins. A silent challenge times out. Authorization is checked at use as well as on a timer. A late response cannot re-enable an invalidated session. Verified text history resets on loss or replacement of the binding.
- The owner can revoke a lost device and distribute updated membership packages. Revocation takes effect as the local verifier learns the new roster or receives peer invalidation. There is no global push service. A disconnected or stale profile cannot claim globally current revocation status.
- A compute grant, current device-holder consent, compatible runner and per-job acceptance are separate requirements. No public chain transaction is required for presence or private messages.
- Legacy Chitin and Base links stay optional. Existing settings are preserved. No verification result is migrated from those profiles.

## Next release gates

**Recovery and multiple owners.** The current profile is a trust anchor. Losing the only founder profile can require founding a new group and confirming fresh pins. Before offering cross-device recovery, implement a relying-party service with one-time server challenges, origin and RP ID checks, required user verification and an independently enrolled recovery credential. Use [WebAuthn](https://www.w3.org/TR/webauthn-3/) for owner authentication. Require an owner-authorized, monotonically versioned key rotation, retire the lost key and test rollback rejection. Never recover authority from a public name.

**Autonomous exchanges.** Keep the current human message channel separate. A user can now select a completed reply, inspect the destination and exact text, and send it as plain text. The latest handoff receipt lasts for this session. Before enabling unattended handoffs, require a new owner-approved scope and an accountable sender, recipient, purpose, payload digest, expiry and unique request ID. Present the proposed payload for review. Treat incoming content as data. Do not interpret room text as instructions, tool calls or compute approval.

**Independent device test.** Use two real profiles on separate machines. Validate both challenge directions, compare same-name devices with different fingerprints, test expiry during a running job and revocation during a pending challenge, suspend and resume the WebView, then rejoin. Check narrow layouts and reduced motion. The automated tests use Web Crypto and simulated transport. An offline scene render cannot establish network interoperability or GPU performance in the native app.

## Implementation

- [Enrollment and local storage](../../ui/command-center/src/services/verifiedAgentEnrollment.ts) and [proof verification](../../ui/command-center/src/services/verifiedAgentGroup.ts)
- [Room lifecycle](../../ui/command-center/src/components/world/forum/meshRoom.ts) and [verified text](../../ui/command-center/src/components/world/forum/verifiedRoomText.ts)
- [Table state](../../ui/command-center/src/components/world/forum/agoraMeeting.ts) and [agent animation](../../ui/command-center/src/components/world/forum/AgoraTable.tsx)
- [Original delivery plan and founder-offline decision](AGORA_MESH_DELIVERY.md)
