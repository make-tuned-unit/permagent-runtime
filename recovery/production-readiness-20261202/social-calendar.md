# Calendar still generation: MFlux path

## Scope

This addendum covers the optional still path through ordinary Calendar `social_post` cards. It includes deterministic adapter fixtures and a separate real offline Z-Image-Turbo acceptance. Neural generation requires an operator-provisioned MFlux model service plus the separate loopback Calendar adapter; neither service is bundled or started by the product. The synthetic fixture proves product wiring only; the real run proves that one pinned model produced a Calendar-sized still on this host, not general image quality. No social provider, post, credential, or owner profile was used.

## Actual product path

- Calendar `Add post` creates a normal `social_post` card. The API enriches it with draft status, format, channel, scheduled time, and `mediaStatus=queued`, then queues generation: [cards.rs](../../crates/goose-server/src/routes/cards.rs#L333) and [grow_media/mod.rs](../../crates/goose/src/grow_media/mod.rs#L260).
- The media worker tries the configured `mflux_url` (default `http://127.0.0.1:7861`) and requests dimensions from the selected format. `text`/`carousel`/`compose` use 1080×1350; `reel` uses 1080×1920. A valid result records `source=mflux`; any generation error composes a project-branded PNG and records `source=compose`: [still.rs](../../crates/goose/src/grow_media/still.rs#L17) and [grow_media/mod.rs](../../crates/goose/src/grow_media/mod.rs#L646).
- The UI loads the generated still through `PostStill`, shows it on the Calendar card, and lets a draft regenerate the still: [CalendarLens.tsx](../../ui/command-center/src/components/grow/CalendarLens.tsx#L343) and [cards.rs](../../crates/goose-server/src/routes/cards.rs#L1055). The file route checks the project/card relationship before returning media bytes.
- `mflux_url` is a daemon config setting; no first-party MFlux settings panel or model runtime is shipped. The source tree includes the optional loopback bridge described below. The initial read-only inventory found no installed MFlux command/package, no listener on the default port, and no matching locally cached model. A later explicitly authorized test used separate task scratch; it did not change operator settings or install into the app.

## Local MFlux adapter

The upstream compatibility check found a maintained community server, [mfluxible](https://github.com/wesbiggs/mfluxible), also listed by the [official mflux release notes](https://github.com/mflux-community/mflux/releases). It provides `/health` and OpenAI-compatible `POST /v1/images/generations`, but not Calendar's `/v1/images/generate`; its image response is JSON base64, and MFlux rounds dimensions down to multiples of 16. The first-party bridge at [adapter.py](../../scripts/calendar-mflux-adapter/adapter.py) maps the request/response contracts. It rounds target dimensions up to a 16px canvas and center-crops the returned PNG with macOS `sips`, then checks exact dimensions/size before returning bytes. It is numeric-loopback-only, one generation at a time, bounds prompts/bodies/images and timeouts, rejects redirects, requires JSON, validates Host and Origin, closes inbound idle connections, and uses private temporary crop files. The reviewed default is mfluxible 0.9.3 with the z-image-turbo model alias. Operators can configure another compatible server/model in environment variables; HTTP callers cannot select it. Setup and requirements are in [the adapter README](../../scripts/calendar-mflux-adapter/README.md).

The initial machine inventory found no installed model runtime or cache and insufficient free scratch to provision the recommended model. Later, release validation placed the publisher-issued `mflux-community/z-image-turbo-mflux-q4` checkpoint at revision `f427e257d8e6ffa03edd4d9ac554a05809da456c` into separate private task scratch and verified its 11 files. The offline harness, [calendar-mflux-neural-e2e.py](agent-stress/calendar-mflux-neural-e2e.py), checks that manifest and the local transformer marker before it can start mfluxible. It requires explicit owner authorization, a confirmed candidate daemon SHA, and current memory/disk headroom.

The first authorized real run used candidate daemon SHA-256 `33fabe146c90d698a3b0149c5e112488cf7be8283672f84d213896bac145a7a7`. It reached `source=compose` after model progress reached step 6/9 at about 84 seconds. The former harness did not retain the exact failure body or full elapsed time. The successful same-prompt run below took 128 seconds, confirming that the old 108-second bridge window was too short for this workload; the first run's specific error remains unrecorded. See [initial run receipt](agent-stress/calendar-mflux-neural-e2e-20261202.json).

After extending the bounded request window, the real acceptance passed against daemon SHA-256 `bf2a2f9c8a6b36cea455b099d0377ccde9842ae51a7a41070d2d510eba116f51`. The pinned q4 Z-Image-Turbo completed its nine default steps and returned a `source=mflux` PNG for an ordinary text/LinkedIn Calendar card in 128.031 seconds (128.309 seconds create-to-ready). The production media route returned a valid 1200×627 PNG (1,095,882 bytes, SHA-256 `8160ee6c4a5dd3d0b83e9a7b966de183200d4583bb48e57418c038e668449098`); reading the same media after restarting the daemon returned byte-identical data. The synthetic lighthouse scene is visibly on brief and has no lettering or watermark. The artifact is [calendar-z-image-turbo-q4-1200x627-20261202.png](agent-stress/calendar-z-image-turbo-q4-1200x627-20261202.png), and the complete [successful receipt](agent-stress/calendar-mflux-neural-success-20261202.json) includes model revision and hashes, source metadata, dimensions, timings, and restart readback. Reproduce with:

```sh
python3 -B recovery/production-readiness-20261202/agent-stress/calendar-mflux-neural-e2e.py \
  --launcher /private/tmp/permagent-20261202-verified-goal-candidate \
  --daemon /private/tmp/permagent-verified-goal-target/debug/permagentd \
  --expected-daemon-sha256 bf2a2f9c8a6b36cea455b099d0377ccde9842ae51a7a41070d2d510eba116f51 \
  --weights-manifest /private/tmp/permagent-calendar-neural-mgd0u8hz/weights.json \
  --receipt /tmp/calendar-mflux-neural-success-20261202.json \
  --png-output /tmp/calendar-z-image-turbo-1200x627.png \
  --authorize-inference
```

The first model-server sandbox failed to initialize MLX Metal shared events, so that run used the explicitly authorized offline process fallback; its external egress was not OS-denied, though only loopback endpoints were observed. For the successful run, the harness preflighted the existing Metal-capable Seatbelt helper used by the split-chat fixture. Its Metal calculation, allowed loopback connection, and denied nonlocal connection all passed, and the model ran under the loopback allowlist. The adapter and candidate daemon were also loopback restricted. The successful receipt records this result. All processes and the disposable daemon profile were stopped/removed; no personal profile, credential, social account, or post was involved.

The timeout chain is now bounded at 240 seconds for the adapter's request to mfluxible and 270 seconds for the daemon's request to the adapter. In mfluxible 0.9.3 the image-generation route has no independent compute deadline; the adapter supplies the upstream HTTP deadline. Calendar media is queued asynchronously, so the UI's card-create request returns promptly and reports durable generation/fallback state rather than holding a request open. The harness observes for up to 300 seconds and records prompt-free adapter error/timing diagnostics. The successful 128.031-second generation validates the longer window for this exact model, canvas, and host; it does not establish latency on other machines or larger canvases. No model steps, dimensions, or output settings were reduced.

The adapter and ordinary Calendar harness were exercised against an mfluxible-shaped synthetic upstream fixture, not a neural model. The fixture returned a deterministic PNG at 1088×1360; adapter output was 1080×1350, stored on an ordinary `social_post` card as `source=mflux`, and read back from Calendar's media route. A malformed upstream image instead produced `source=compose`. Receipts: [valid adapter path](agent-stress/grow-mflux-adapter-calendar-valid.json) and [invalid adapter fallback](agent-stress/grow-mflux-adapter-calendar-invalid.json). To reproduce either:

```sh
python3 -B recovery/production-readiness-20261202/agent-stress/grow-mflux-calendar-e2e.py \
  --launcher /private/tmp/permagent-20261202-run-candidate \
  --expected-daemon-sha256 f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a \
  --mode valid --through-adapter --receipt /tmp/grow-mflux-adapter-valid.json

python3 -B recovery/production-readiness-20261202/agent-stress/grow-mflux-calendar-e2e.py \
  --launcher /private/tmp/permagent-20261202-run-candidate \
  --expected-daemon-sha256 f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a \
  --mode invalid --require-fallback --through-adapter \
  --receipt /tmp/grow-mflux-adapter-invalid.json
```

At the initial inspection the host had an M4 with 16 GiB memory, about 4.8 GiB scratch, no cached model, and no installed `mflux`/`mfluxible`. Upstream's server documentation says Z-Image-Turbo q4 requires about 5.9 GB resident weights, downloads a 33 GB fp32 transformer and creates a separate quantized cache; it needed separate scratch provisioning. The successful task-scratch run now establishes one 1200×627 Calendar output and its latency on this host. It does not establish quality across prompts or feasibility for 1080×1350 / 1080×1920 canvases. Existing [media research](../../docs/design/MEDIA_GENERATION_RESEARCH.md) reports an M4 Schnell q4 run at 512×512 and says 1024×1024 was infeasible on 16 GB. The adapter still requires an operator-provisioned offline model/server and never starts the model service or triggers downloads.

## Product-path evidence

Harness: [grow-mflux-calendar-e2e.py](agent-stress/grow-mflux-calendar-e2e.py). It creates a disposable daemon profile and synthetic project/card, launches the ordinary card creation route, waits for media generation, then reads the file through the production Calendar media route. The daemon is sandboxed to its own loopback port and one ephemeral mock sidecar port; writes and project state are confined to a disposable `/private/tmp` root. The harness removes that root after each receipt.

Reproduce baseline runs with:

```sh
python3 -B recovery/production-readiness-20261202/agent-stress/grow-mflux-calendar-e2e.py \
  --launcher /private/tmp/permagent-20261202-run-candidate \
  --expected-daemon-sha256 8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad \
  --mode valid --receipt /tmp/grow-mflux-valid.json
```

The rebuilt daemon runs used the exact SHA below. Reproduce them with:

```sh
python3 -B recovery/production-readiness-20261202/agent-stress/grow-mflux-calendar-e2e.py \
  --launcher /private/tmp/permagent-20261202-run-candidate \
  --expected-daemon-sha256 f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a \
  --mode valid --receipt /tmp/grow-mflux-fixed-valid.json

python3 -B recovery/production-readiness-20261202/agent-stress/grow-mflux-calendar-e2e.py \
  --launcher /private/tmp/permagent-20261202-run-candidate \
  --expected-daemon-sha256 f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a \
  --mode invalid --require-fallback --receipt /tmp/grow-mflux-fixed-invalid.json
```

Baseline binary: `/private/tmp/permagent-agent-qa-target/debug/permagentd`, SHA-256 `8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad`.

- Valid mock output completed on an ordinary card with `mediaStatus=ready`, `source=mflux`, requested dimensions 1080×1350, and a 1,071,412-byte PNG returned by `GET .../media/still.png`: [baseline valid receipt](agent-stress/grow-mflux-baseline-valid.json).
- Invalid output (`Content-Type: image/png`, 17 non-image bytes) exposed the shipped bug: the ordinary card was marked ready/source=mflux and the media route returned those 17 invalid bytes as `image/png`: [baseline invalid receipt](agent-stress/grow-mflux-baseline-invalid.json).

## Fixed-binary product-path evidence

Both modes passed against the final daemon SHA-256 `f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a` (verified before each run). The valid sidecar payload produced an ordinary card marked `ready`/`source=mflux`; production media readback returned a valid-signature, 1080×1350 PNG of 4,375,748 bytes: [final valid receipt](agent-stress/grow-mflux-final-f90db5-valid.json). The 17-byte invalid payload made the card use `source=compose`; the production media route returned a valid PNG of 27,537 bytes, and `--require-fallback` passed: [final invalid receipt](agent-stress/grow-mflux-final-f90db5-invalid.json). Each run used a distinct disposable profile/project and loopback-only sidecar; run roots were removed after receipts were written.

## Hardening in the candidate source

`still.rs` now caps response and JSON/base64 sizes, accepts only PNG/JPEG image MIME types, validates decoding and exact requested dimensions, converts JPEG to a PNG, and rejects error envelopes. JSON image URLs must match the configured sidecar origin, and redirects are disabled on all sidecar requests. Decode, re-encode, and file I/O run on a blocking worker; the complete PNG is written to a same-directory temporary file and atomically published, so an invalid replacement does not clobber an existing still. The candidate keeps the existing compose fallback and labels it honestly as `source=compose`.

Focused Rust regression coverage uses the existing `wiremock` dev dependency. It covers valid PNG/JPEG, JSON URL and base64 response forms, invalid/non-image/wrong-size data, oversized response and error-envelope handling, same-origin and off-origin URL behavior, redirect refusal, and preserving an existing still on invalid replacement. The final daemon was built and checked by root; no Cargo command was launched from this worker.

## Limits

The synthetic fixture verifies MIME, PNG signature, dimensions, exact media bytes, source metadata, and production file readback. It does not validate visual composition, MFlux model quality, browser-rendered thumbnail appearance, native WebKit behavior, or external publish delivery. Calendar approval/publishing remains a separate explicit user action and was not invoked here. The unchanged compose fallback still renders/saves synchronously inside its async media job; only MFlux decode, re-encode and publication were moved to the blocking worker in this scoped fix.
