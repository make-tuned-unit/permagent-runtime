# Optional Agora TURN relay

Agora remains direct-only by default. Under **Connection details**, a person
can supply a TURN URI, username, and password for the next room in that
browser. The form only accepts `turn:` or `turns:` URIs without URL-embedded
credentials. The password field is masked. Values stay in the local controller
memory, never enter browser storage, logs, room snapshots, or the pasted offer
and answer, and clear on disconnect, error, cancel, hide, or unmount. Editing
an applied relay first clears the old configuration; **Use direct only** is
available before starting a room. Relay-only ICE is an explicit setting.

Each participant configures their own browser. Without relay-only enabled,
WebRTC may use the direct path or the supplied relay. Connection details show
the selected ICE pair's observed route (`direct`, `TURN relay`, or
`not connected or not yet reported`); they do not infer the route from the
configured server.

The local browser fixture runs two independent Chromium contexts with the real
`MeshRoomController` and `VerifiedAgentGroupService`. Coturn 4.19.2 is bound to
loopback only, uses a temporary mode-0600 configuration and generated
credential, disables TLS/DTLS/TCP/CLI, and restricts relay ports to a bounded
UDP range. The fixture uses synthetic identities and text only. It verifies a
signed group handshake, relay-only selected candidate stats on both peers, a
verified text message over the relayed channel, and absence of the generated
TURN credentials from both signaling blobs and room snapshots.

- [Reproducible fixture](mesh-turn-loopback-e2e.mjs)
- [Sanitized receipt](mesh-turn-loopback-e2e.receipt.json)

Focused coverage lives in `ui/command-center/src/components/world/forum/meshRoom.test.ts`
and `MeshAgoraControls.test.tsx`. Native/default-enablement remains subject to
the regular app WebKit review; this is an opt-in browser-local relay path and
does not provide a hosted relay service.
