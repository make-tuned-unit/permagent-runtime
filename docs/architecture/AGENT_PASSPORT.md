# Who stands behind this agent?

**Offline pilot · 14 December 2026**

An agent passport is a signed statement from a verifier you trust. The verifier met a person, checked evidence against a private account record, watched them accept responsibility for the named agent on the enrolled device, and checked the signed request. Agora separately checks that the same device holds the key in this room. The owner can run several agents. Their personal details stay with the verifier.

## What the claims mean

| Signal | Who supplies the evidence | What remains unknown |
| --- | --- | --- |
| Device verified | Both devices prove possession for the live connection and the group owner confirms its roster | The person behind either device |
| Owner checked in person | An independently pinned issuer signs a passport for the exact group, device key, and agent name | Whether that person is present now or approved a particular action |
| Handoff receipt | The sender's app records the recipient device, source, time and digest of the reviewed text | Delivery, reading, or endorsement by the recipient |
| Command approval | The runtime links a one-time skill decision to the attempted execution and the approving actor | Whether that local actor is the person in an Agora passport |

A trusted issuer can lie. Different signing keys cannot guarantee different operators. A compromised app can use an unlocked device key. Someone with two devices or several accounts could control them all. This pilot makes no claims of global person uniqueness, hardware protection, legal liability, a NIST assurance level or conformance with a credential interchange standard. No wallet or public transaction is involved.

## Issue a passport

Use an independent operator on a separate trusted machine. Use matching versions of the app at both ends. The issuer requires Node 24 and a private POSIX directory. This pilot stores the signing key in a mode-0600 file. Use disposable keys and synthetic accounts for evaluation. Replace file signing with a protected signing service before operating at scale.

1. Run the following commands from the repository on the verifier machine. The directory must be new on first initialization. Preserve the key and SQLite registry together. Only the fingerprint is public.

```sh
cd ui/command-center
export PASSPORT_DESK_HOME="$HOME/.permagent-proofing-pilot"
passport_desk() { node --experimental-transform-types scripts/passport-desk.mjs "$@"; }
passport_desk init
passport_desk pin
```

2. The app administrator can set `VITE_PASSPORT_ISSUER` to the full `sha256:…` fingerprint before building. Otherwise each participant independently confirms the verifier's fingerprint in **Settings → Persona → Agent passports**. Obtain it directly from the organization or verifier. Never trust an issuer suggested only by a peer or presented document. Removing a personal pin stops trusting its passports locally.
3. The operator verifies the person's account against validated identity evidence in person, checks that the portrait matches, explains disclosure and revocation, and obtains consent. Stop on a mismatch or coercion concern. Use the verifier's existing opaque UUIDv4 account reference. The operator must maintain the actual account mapping and incident contact separately. Never put a name, document number, ID scan, biometric or email into this tool.
4. Run `passport_desk challenge`. Give the resulting JSON to the person. It lasts five minutes. In **Agora → Verified groups**, select the group, open **Agent passport**, paste the challenge and read the commitment. The person signs with their device. The verifier watches this step, receives the signed request and saves it privately as `request.json` in the desk directory. Verify that both screens show the same complete digest, agent, group and device. Reject a forwarded screenshot or an unattended request.

```sh
passport_desk inspect < "$PASSPORT_DESK_HOME/request.json"
```

5. Set `ACCOUNT_REF` to the operator's opaque account UUID and `MATCHED_DIGEST` to the digest the operator compared on the two screens. Only the operator can issue. The flag records their assertion of an attended check. Software cannot observe what happened at the desk.

```sh
passport_desk issue "$ACCOUNT_REF" "$MATCHED_DIGEST" --witnessed-in-person < "$PASSPORT_DESK_HOME/request.json"
```

6. Give the resulting signed JSON to the person, who uses **Check and save**. The document contains the agent name, group and key, a random passport ID, issuer, acceptance digest, dates and status. Agent names themselves may reveal identity. Use an alias. The registry privately retains the signed request and account reference. A unique nonce and a SQLite transaction prevent two issuances from the same challenge.
7. Establish a [verified room](PERMAGENT_ID.md). Open **Peer passport** and choose **Present my passport**. Either participant can decline. The receiver validates the signature, configured issuer, agent, group, live key, date window and remembered withdrawals. The app checks that the issuer key differs from both participants and the group's owner and issuer keys. The other participant can retain or correlate a copy. A copied passport alone cannot prove possession in another room.

## Report, suspend and replace

Use the ID from **Check the record** and contact the issuer privately. Operators should authenticate the requester, review the signed request and any incident evidence, and record the case under their own access and retention controls. The lookup output is private. The last two commands emit signed status documents.

```sh
passport_desk lookup "$PASSPORT_ID"
passport_desk refresh "$PASSPORT_ID"
passport_desk revoke "$PASSPORT_ID"
```

When an owner reports an account compromise, the operator can review all agents on that private account with `passport_desk inventory "$ACCOUNT_REF"`. After authenticating the owner and confirming the scope, `passport_desk freeze "$ACCOUNT_REF" --withdraw-all` permanently withdraws every passport for that reference and blocks new issuance to it. Keep this inventory private. Run `refresh` for each affected ID and distribute each signed withdrawal separately. A frozen reference cannot be restored in the pilot. An unrelated account remains active.

Issuer status lasts at most 24 hours. A refresh requires the same issuer and stops after 90 days from the witnessed check. Revocation is terminal for that ID. Deliver the withdrawal to participants through an independent trusted channel. The holder imports it in **Agent passport** and peers can use **Check a signed status update** in the room. Each profile remembers a signed revocation even if presented with an earlier valid copy. A fresh profile, cleared storage, a rolled-back clock or a verifier that has yet to receive the withdrawal limits this guarantee. There is no global push. Keep the status window visible and do not depend on the badge for real-time authorization.

The holder can remove the local copy. The group administrator must separately revoke the lost device and distribute the new roster to end membership. Stop outstanding work and revoke other credentials independently. To replace the device, repeat enrollment and the in-person check on a new key. Losing the only group administrator can require a new group. No automatic transfer or passkey recovery is available.

## Accountability and release gates

- **Agora** lets a user inspect a completed reply, recipient and exact payload before sending it as ordinary text. Changes invalidate review. The receipt is private, session-only and includes a SHA-256 digest. Incoming text never approves execution.
- **Command skills** spend an Inbox one-time grant before launch. The grant covers the project, manifest including verifier, working directory, input digest and calling session. Older unbound skill requests need a fresh decision. Existing allowlists, unattended policies and goal checks are separate. Approval does not freeze files or sandbox the process.
- **Before public use**, require fresh owner authentication on consequential actions. Bind the challenge to the passport, recipient, purpose, payload hash and one-time action ID. Let users inspect and revoke delegated scopes. Connect receipts to that principal only after verifying the binding. Build an accessible appeal and reproofing path, protected issuer storage, audited registry access and privacy-preserving status distribution. Test recovery, revocation and independent machines under loss of connectivity.

## Design references

The distinction between evidence validation and matching a person to that evidence follows [NIST identity proofing guidance](https://pages.nist.gov/800-63-4/sp800-63a.html). The future authentication step can use [WebAuthn](https://www.w3.org/TR/webauthn-3/). For issuer privacy and revocation distribution, see the [W3C credential privacy considerations](https://www.w3.org/TR/vc-data-model-2.0/#privacy-considerations) and [Bitstring Status List](https://www.w3.org/TR/vc-bitstring-status-list/).
