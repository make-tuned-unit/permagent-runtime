# Verified-room network estimate UI

This isolated Chromium check connects two synthetic verified-room profiles,
first over direct ICE and then through a loopback-only coturn relay. It mounts
the shipped `VerifiedRoomText` panel around the fixture's live
`MeshRoomController`, clicks **Check link latency**, opens **Network estimate**,
and enters a 64-token scenario. It captures desktop and 390px/320px layouts and
fails if the panel or page scrolls horizontally.

Run from the candidate repository root:

```sh
node recovery/production-readiness-20261202/agent-stress/mesh-link-diagnostic-ui.mjs
```

The harness uses installed Playwright/Chrome and coturn, starts its own Vite and
TURN listeners on loopback, allows no non-loopback browser requests, generates
ephemeral synthetic keys/credentials, and removes its temporary profile/cache
and mount file. `receipt.json` records the actual selected path and the browser
stats available in that run. Here both direct and relayed routes were reported;
RTT was available, while Chrome did not provide `availableOutgoingBitrate`, so
the panel showed the payload size and explained which measurement was missing. Near the chat composer, checking the link shows only the current route and latency. Transfer assumptions and the token-count control appear when the user opens the estimate. The displayed RTT and upload values are browser statistics that
can vary; the scenario is not a guaranteed transfer time or mathematical lower
bound. This Chromium overlay is not native WebKit validation.

Screenshots:

- Direct path: [`direct-desktop.png`](direct-desktop.png),
  [`direct-390px.png`](direct-390px.png), [`direct-320px.png`](direct-320px.png)
- TURN path: [`relay-desktop.png`](relay-desktop.png),
  [`relay-390px.png`](relay-390px.png), [`relay-320px.png`](relay-320px.png)

The 1,152-byte size reference uses the pinned SmolLM2 config (`hidden_size` 576,
`torch_dtype` bfloat16): [pinned `config.json`](https://huggingface.co/mlx-community/SmolLM2-135M-Instruct/blob/422de227b90002f443a21a58b1087f6ee7632731/config.json).
The room does not load or run that model, and this diagnostic does not dispatch
group compute.
