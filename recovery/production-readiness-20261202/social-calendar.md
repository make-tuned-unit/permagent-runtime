# Calendar still generation: MFlux path

## Scope

This addendum verifies the optional neural still path through an ordinary Calendar `social_post`. The mock sidecar is loopback-only and returns a deterministic synthetic PNG; this is a product-path/integration check, not evidence of neural image quality or a real MFlux model runtime. No social provider, post, credential, or owner profile was used.

## Actual product path

- Calendar `Add post` creates a normal `social_post` card. The API enriches it with draft status, format, channel, scheduled time, and `mediaStatus=queued`, then queues generation: [cards.rs](../../crates/goose-server/src/routes/cards.rs#L333) and [grow_media/mod.rs](../../crates/goose/src/grow_media/mod.rs#L260).
- The media worker tries the configured `mflux_url` (default `http://127.0.0.1:7861`) and requests dimensions from the selected format. `text`/`carousel`/`compose` use 1080×1350; `reel` uses 1080×1920. A valid result records `source=mflux`; any generation error composes a project-branded PNG and records `source=compose`: [still.rs](../../crates/goose/src/grow_media/still.rs#L17) and [grow_media/mod.rs](../../crates/goose/src/grow_media/mod.rs#L646).
- The UI loads the generated still through `PostStill`, shows it on the Calendar card, and lets a draft regenerate the still: [CalendarLens.tsx](../../ui/command-center/src/components/grow/CalendarLens.tsx#L343) and [cards.rs](../../crates/goose-server/src/routes/cards.rs#L1055). The file route checks the project/card relationship before returning media bytes.
- `mflux_url` is a daemon config setting; no first-party MFlux settings panel or sidecar/runtime is shipped in this tree. Read-only local checks found no MFlux command/package, no listener on the default port, and no matching locally cached MFlux model. No model was loaded or downloaded.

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
