# Multi-Device Permagent — Hub and Spoke (ruled 2026-07-11)

Jesse's directive: install Permagent on every device, with the strongest home
machine (the M4) as the server for the largest local model. This document is
the architecture ruling for how that works.

## The core decision: don't sync — connect

**One Brain, one truth.** The hub (the most capable machine: most RAM, most
storage, always on) runs the daemon, the Brain (Spectral), the Librarian, all
local models, and holds every byte of user data. Every other device is a
**client of the hub over the tailnet** — it renders state and issues API
calls; it stores nothing but its pairing token.

This answers the "we don't use auth — how do they sync?" question by
dissolving it:

- **No sync** → no conflict resolution, no CRDTs, no merge bugs, no
  eventually-consistent Brain. A phone and a laptop looking at the Decision
  Inbox are looking at the same rows on the hub.
- **No accounts** → "auth" is *device pairing*. Since #628 every companion
  holds its OWN bearer token from the hub's device registry
  (`secrets/device_tokens.json`, hashes only): adding a device = Settings →
  Devices names it and mints a one-time claim code; the pairing URL carries
  `#claim=<code>`, which the device exchanges on first load for its own token
  (`api.ts` `exchangeClaim()`), so the URL goes inert after one use. Removing
  one device = revoking its entry (Settings → Devices), nothing else
  re-pairs. The hub's own `daemon_token` remains valid (legacy `#token=`
  URLs still capture, `api.ts` `browserToken()`); rotating that file remains
  the master kill-switch.
- **Transport identity/encryption is Tailscale's job.** The tailnet already
  gives every device a stable, WireGuard-encrypted, ACL-able identity. We do
  not rebuild that layer; the bearer token gates the app, the tailnet gates
  the network.

## Data placement (the "strongest device" rule)

Storage and compute follow capability, exactly as directed:

| Concern | Placement | Why |
|---|---|---|
| Brain / memories / graph | Hub only | Recall and enrichment run next to the model; the data never travels except as query results |
| Local models (Ollama, Kokoro, sherpa) | Hub | The M4 runs the largest model any device can benefit from |
| Sessions, projects, decisions, journal | Hub (already single-DB) | Single-writer, no distribution needed |
| Client devices | Per-device pairing token + UI state only | A lost phone leaks one individually revocable token (#628), zero data |

**Latency analysis (why thin-client wins):** tailnet RTT is ~1–5 ms on LAN
and ~10–40 ms over WAN/DERP. Every heavy operation a client asks for —
recall, chat inference, describe — is dominated by *hub-side compute*
(hundreds of ms to seconds). The network share is noise. The only operations
where RTT is user-visible are keystroke-level interactions, which are all
client-local. Verdict: no satellite caches until real usage shows an
off-network need; when it does, the answer is a **read-through cache on the
satellite** (never a second writable Brain) or the Mesh track (#306).

## Enablement (all seams exist today)

1. **Enable Tailscale Serve in Settings → Devices.** The daemon stays bound
   to `127.0.0.1:3001`; Tailscale Serve proxies the hub onto the tailnet and
   nowhere else. This is the supported remote-access topology. Do not bind the
   app daemon to `0.0.0.0` to make pairing work: that exposes its listener on
   every network interface, while Serve provides the intended tailnet-only
   path. The device page reports the Serve URL before a pairing link is made.
2. **Pair a device:** Settings → Devices on the hub names the device and
   mints a one-time pairing URL
   (`http://<magicdns-name>/ui/#claim=…`, single-use, 10-min expiry — #628).
   The companion must be connected to that tailnet and able to resolve the
   hub's MagicDNS name. Any browser on the tailnet — phone, laptop, tablet —
   becomes a full Permagent client with its own revocable token (#366's
   bootstrap seam, upgraded). The web UI is served by the daemon at `/ui`.
3. **Biggest-model access from anywhere:** clients talk to the hub daemon, so
   they inherit its models automatically. A second *daemon* (e.g. a laptop
   wanting local tools but hub inference) points its Ollama provider at the
   hub via the existing `OLLAMA_HOST` config — no code needed.

## The native iOS app (SwiftUI)

The phone deserves better than a webview: **`ios/PermagentMobile`** is the
native SwiftUI client — on-brand (deep-void dark, cyan `#00D5FF` → violet
`#8D44AE`, glass materials), speaking the same daemon API with the same
pairing model. v1 surfaces are the *supervision* set: chat with the agent,
Decision Inbox (approve/decline), active goals, Control (agents, features,
pronunciation, model), and live notifications from `/events`. World View
and Build stay desktop-class surfaces.

The iPhone pairs through the same Tailscale Serve URL. The ordinary Watch app
relays through its paired iPhone using WatchConnectivity; it does not connect
to the tailnet. The separate watch-only `/voice` credential path uses the
opt-in, TLS-pinned LAN voice gateway and is not the iPhone pairing path.

Build/verify note: Swift compiles only where Xcode lives (the mini); the
scaffold is authored to be opened as an Xcode project there. CI does not gate
`ios/` yet.

## The Apple Watch companion

`ios/PermagentMobile/PermagentWatch` is an embedded watchOS 10 app. Installing
the iOS app on a paired iPhone installs the Watch app (Watch → App Store →
automatic install is on by default). Scope is two buttons: **orb chat**
(the Möbius mark stays on screen while you talk; turns join the phone's
hub session) and **note dictate** (record on the watch, Whisper on the
Mac, project chosen by voice). Transport is WatchConnectivity through the
iPhone, not the tailnet — watchOS cannot run Tailscale, and the phone
already holds the pairing token. A recording made while the phone is
unreachable is queued and sent on reconnect.

## Explicit non-goals (for now)

- Multi-user (the daemon is single-user `default` throughout — a second
  *person* is a second hub).
- Peer-to-peer/split inference — that is the Mesh research track (#306/#321),
  which the M0 spike showed needs speculative decoding to beat the per-token
  RTT wall. Client-server to the hub is the shipping topology.
- Offline mutation on satellites (would reintroduce sync; revisit only with
  a concrete need).
