# Calendar MFlux adapter

This macOS-only, loopback HTTP bridge adapts the candidate Calendar daemon's
still endpoint to the upstream `mfluxible` server. It does not download models,
install packages, start MFlux, or access a remote host. Calendar keeps its
existing `mflux_url` setting; point it at `http://127.0.0.1:7861` while this
bridge is running.

The adapter accepts only the three fixed Calendar canvases (1080×1350,
1080×1920, and 1200×627), limits prompts and response bytes, permits one
generation at a time, refuses redirects and non-loopback upstreams, and has a
240-second upstream response timeout. It rounds each requested dimension **up** to a
multiple of 16, because MFlux floors nonmultiples down; then macOS `sips`
center-crops the generated PNG to the exact Calendar dimensions. The decoded
source canvas is limited to 2.2 megapixels and the final PNG to 16 MiB. Crop
files live in a mode-0700 temporary directory and are removed after response.
The daemon allows 270 seconds for the bridge to return, so a bridge timeout can
reach the existing locally composed fallback before the daemon gives up.

## Model server

Use a separate Python 3.11+ Apple Silicon environment. The reviewed upstream
release is `mfluxible==0.9.3` (PyPI wheel SHA-256
`2ea655331a7f7522e76e0439f50bd779d8047c1a92bc7b814de4bc3c4d01e7e4`) with
`mflux==0.24.0` pinned explicitly. Install these only after the operator has
chosen a disk location and model. They are not part of the Permagent install.
The bridge checks `/health` for that exact server version and model alias; it
rejects other versions or model choices.

These defaults are the documented recommendation. An operator with a different
already-installed `mfluxible` release that has the same checked API shape can
set `MFLUX_ADAPTER_EXPECTED_VERSION` and `MFLUX_ADAPTER_MODEL` in the adapter's
environment. The model key must be lowercase alphanumeric/hyphen and is never
accepted from an HTTP request. This retains an operator's compatible local
server/model while preventing browser callers from selecting arbitrary GPU
work.

`z-image-turbo` is the pinned initial model choice. Its `mfluxible` 0.9.3 model
spec uses nine denoising steps. A real 1200×640 Calendar canvas acceptance on a
16 GiB Apple Silicon host reached step 6 after roughly 84 seconds, then the
Calendar card fell back to a locally composed still under the former 108-second
bridge deadline; the first harness did not retain the exact failure body. This
is consistent with a request that outlived the old deadline, but does not prove
that was the specific failure. Four
minutes is a bounded request window that leaves time for the remaining steps
and final encoding without changing the model's steps, guidance, or image
dimensions. The server itself has no separate image-generation deadline in
this release; the bridge's upstream HTTP client supplies it. The daemon's
270-second limit is deliberately longer than that 240-second bridge limit.
At the observed pace, linear extrapolation from step 6/9 is about 126 seconds
for nine steps; that is an estimate, not a measured completion. The 240-second
cap allows substantial startup/encoding variance while remaining finite.
Calendar queues media work and returns immediately; the UI tracks the card's
durable `generating`/`ready` state rather than holding a single HTTP request
open for the full model run. A queued card therefore has no separate UI request
deadline.

The pinned model choice has q4 weights at
about 5.9 GB resident and a 33 GB fp32 transformer download, plus a separate
quantized cache. Do not start provisioning on a machine without enough free
disk for both copies and adequate unified-memory headroom for 1088×1920
generation. The original source audit found no cached model and less than 5 GB
free scratch, so no generation was possible then. A later authorized QA run
provisioned the publisher-issued q4 revision into private task scratch and
verified an ordinary 1200×627 Calendar generation. See the neural Calendar
receipt in `recovery/production-readiness-20261202/social-calendar.md` for the
result and limits. Existing Media Research also reports Schnell q4 generation
at 512×512 but says 1024×1024 was not feasible on a 16 GB M4. Other Calendar
canvases (1080×1350 and 1080×1920) remain unverified.

An explicit installation step, when the model server is appropriate for the
machine, is:

```sh
python3 -m venv "$MODEL_ROOT/venv"
"$MODEL_ROOT/venv/bin/python" -m pip install 'mfluxible==0.9.3' 'mflux==0.24.0'
```

Provision the checkpoint into the selected local Hugging Face cache in a
separate deliberate step. Record the resolved checkpoint revision and hashes
with the operator's model receipt. The adapter itself never invokes pip or
Hugging Face and cannot fetch missing weights.

The server resolves its named checkpoint through the local Hugging Face cache;
`MFLUXIBLE_MODEL_DIR` contains its separate quantized cache. Put both caches on
the operator-selected disk. Pre-provision them intentionally, then use the
offline flags below so a missing file fails at startup rather than triggering
a download. A server that reports `model_loaded: true` is required before
Calendar will use this adapter.

Example with an existing offline model cache at `$MODEL_ROOT`:

```sh
export HF_HOME="$MODEL_ROOT/huggingface"
export XDG_CACHE_HOME="$MODEL_ROOT/cache"
export MFLUXIBLE_MODEL_DIR="$MODEL_ROOT/cache/mfluxible"
export HF_HUB_OFFLINE=1
export TRANSFORMERS_OFFLINE=1
export MFLUXIBLE_CONFIG=none
export MFLUXIBLE_MODEL=z-image-turbo
export MFLUXIBLE_QUANTIZE=4
export MFLUXIBLE_MLX_CACHE_LIMIT_MB=1024
export MFLUXIBLE_HOST=127.0.0.1
export MFLUXIBLE_PORT=8420
mfluxible-server
```

In a separate terminal, inspect the server before starting the bridge:

```sh
curl --fail --silent http://127.0.0.1:8420/health
```

Confirm the response reports version `0.9.3`, names `z-image-turbo`, and has
`model_loaded: true`. The bridge uses only that numeric loopback upstream and
refuses otherwise.

## Start the bridge

With the operator's Python environment active:

```sh
MFLUX_ADAPTER_UPSTREAM_URL=http://127.0.0.1:8420 \
MFLUX_ADAPTER_PORT=7861 \
python3 scripts/calendar-mflux-adapter/adapter.py
```

For another reviewed compatible version/model, add values such as
`MFLUX_ADAPTER_EXPECTED_VERSION=0.9.2 MFLUX_ADAPTER_MODEL=flux-schnell` to the
environment.

It binds only `127.0.0.1`; there is no host/bind-address option. Configure the
candidate daemon's existing `mflux_url` setting to
`http://127.0.0.1:7861`. If the service is unavailable, not loaded, times out,
returns an invalid image, or has incompatible output dimensions, the daemon's
existing compose fallback remains responsible for the card. Generation POSTs
must use `application/json` and the exact numeric loopback Host. Browser
requests with a foreign Origin are rejected; the daemon's server-side call
does not send Origin. Idle inbound connections are closed after five seconds.

## Tests

These tests need only the Python standard library and macOS `sips`; their fake
upstream is deterministic synthetic PNG data, not generated media:

```sh
python3 -B -m unittest -v scripts/calendar-mflux-adapter/test_adapter.py
```

The Calendar end-to-end harness also supports `--through-adapter`. It exercises
an ordinary candidate `social_post` card through the bridge and production
media readback, while its loopback upstream fixture mimics mfluxible's
`/health` and `/v1/images/generations` contract. This checks API compatibility,
not an actual neural model run.

For the explicitly authorized offline neural acceptance only, use
`recovery/production-readiness-20261202/agent-stress/calendar-mflux-neural-e2e.py`.
It checks the pinned `weights.json` revision, the local transformer index marker,
and installed package versions before it starts the model server. It requires
`--authorize-inference`, enforces host-memory/disk thresholds, disables model
downloads, and runs the model server, bridge, and isolated candidate daemon in
separate loopback-only sandboxes where Metal permits. The ordinary text/LinkedIn
card is read back before and after a daemon restart; the PNG bytes must match.
Failed runs include a prompt-free structured adapter outcome with elapsed
milliseconds and the bounded error text. This harness is for controlled
acceptance, not an app installation step. Do not start it until the model owner
has released the inference slot and the candidate daemon SHA is confirmed.

## Upstream references

- [mflux 0.24.0 release](https://github.com/mflux-community/mflux/releases)
- [mfluxible 0.9.3 on PyPI](https://pypi.org/project/mfluxible/0.9.3/)
- [mfluxible API docs](https://github.com/wesbiggs/mfluxible/blob/897fa9838fb1be839af1f324c97ebaac72b97dc0/docs/api.md)
- [mfluxible model cache and hardware requirements](https://github.com/wesbiggs/mfluxible/blob/897fa9838fb1be839af1f324c97ebaac72b97dc0/docs/server.md)
- [MFlux dimension handling](https://github.com/mflux-community/mflux/blob/main/src/mflux/models/common/config/config.py)
- [Candidate media-generation research](../../docs/design/MEDIA_GENERATION_RESEARCH.md)
