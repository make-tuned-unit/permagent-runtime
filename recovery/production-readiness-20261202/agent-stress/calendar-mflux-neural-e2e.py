#!/usr/bin/env python3
"""Run one real MFlux still through an ordinary Calendar card.

All state is isolated under /private/tmp. The first-party adapter and candidate
daemon run in loopback-only sandbox profiles. The model server uses the
established Metal-capable loopback Seatbelt profile when its preflight passes;
an explicitly authorized, offline process mode exists only if Metal requires
it. This harness refuses
to start model inference without the downloaded weights manifest, the upstream
cache marker, a matching daemon SHA, an explicit authorization flag, and fresh
host headroom.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

SCRATCH = Path("/private/tmp/permagent-calendar-neural-mgd0u8hz")
MODEL_DIR = SCRATCH / "cache/mfluxible/z-image-turbo-q4"
SERVER_PORT = 8420
ADAPTER_PORT = 7861
PINNED_REVISION = "f427e257d8e6ffa03edd4d9ac554a05809da456c"
OLD_DAEMON_SHA = "ba2c"
SPLIT_HARNESS = Path(__file__).resolve().parent / "split-chat/harness_common.py"
SCENE_TITLE = "Lighthouse at dawn"
SCENE_DESCRIPTION = (
    "Synthetic editorial still: a small white lighthouse on a rocky headland at dawn, "
    "quiet indigo sea and pale apricot horizon, cinematic natural light, restrained "
    "composition, no lettering, no logos, no watermark."
)


def sha(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def request(base: str, path: str, token: str | None = None,
            method: str = "GET", payload=None, timeout: float = 15):
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = Request(base + path, data=data, headers=headers, method=method)
    try:
        with urlopen(req, timeout=timeout) as response:
            return response.status, response.headers, response.read()
    except HTTPError as error:
        with error:
            return error.code, error.headers, error.read()


def resource_snapshot() -> dict:
    memory = subprocess.run(["memory_pressure", "-Q"], capture_output=True,
                            text=True, timeout=5, check=True).stdout
    swap = subprocess.run(["sysctl", "vm.swapusage"], capture_output=True,
                          text=True, timeout=5, check=True).stdout.strip()
    disk = subprocess.run(["df", "-k", "/private/tmp"], capture_output=True,
                          text=True, timeout=5, check=True).stdout.splitlines()[-1].split()
    line = next((row for row in memory.splitlines()
                 if "System-wide memory free percentage:" in row), "")
    free_pct = float(line.rsplit(":", 1)[1].strip().rstrip("%")) if line else None
    return {"memory_free_percent": free_pct, "swap_usage": swap,
            "private_tmp_available_bytes": int(disk[3]) * 1024}


def manifest_revision(value):
    if isinstance(value, dict):
        for key, item in value.items():
            if key.lower() in {"revision", "commit", "resolved_revision", "model_revision"}:
                if isinstance(item, str) and item == PINNED_REVISION:
                    return item
            found = manifest_revision(item)
            if found:
                return found
    elif isinstance(value, list):
        for item in value:
            found = manifest_revision(item)
            if found:
                return found
    return None


def verify_model_cache(manifest_path: Path) -> dict:
    if not manifest_path.is_relative_to(SCRATCH.resolve()):
        raise RuntimeError("refusing to read a model manifest outside task scratch")
    if not manifest_path.is_file():
        raise RuntimeError("refusing to start: verified weights.json is not present")
    try:
        manifest = json.loads(manifest_path.read_text())
    except (OSError, json.JSONDecodeError) as exc:
        raise RuntimeError("refusing to start: weights.json is unreadable") from exc
    revision = manifest_revision(manifest)
    if revision != PINNED_REVISION:
        raise RuntimeError("refusing to start: weights.json does not identify the pinned model revision")
    marker = MODEL_DIR / "transformer/model.safetensors.index.json"
    if not marker.is_file():
        raise RuntimeError("refusing to start: mfluxible transformer index marker is missing")
    partials = list(MODEL_DIR.rglob("*.part"))
    if partials:
        raise RuntimeError("refusing to start: model cache still contains partial download files")
    version_probe = subprocess.run(
        [str(SCRATCH / "venv/bin/python"), "-c",
         "import importlib.metadata as m; print(m.version('mfluxible')); print(m.version('mflux'))"],
        capture_output=True, text=True, timeout=10, check=True)
    versions = version_probe.stdout.splitlines()
    if versions != ["0.9.3", "0.24.0"]:
        raise RuntimeError(f"isolated model environment versions do not match pins: {versions!r}")
    return {"revision": revision, "weights_manifest_sha256": sha(manifest_path),
            "transformer_index_sha256": sha(marker),
            "verified_file_count": len(manifest.get("files", []))
                if isinstance(manifest, dict) and isinstance(manifest.get("files"), list) else None,
            "mfluxible_version": versions[0], "mflux_version": versions[1]}


def stop_process(proc: subprocess.Popen | None, timeout: float = 20):
    if proc is None or proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
        proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait(timeout=5)


def start_process(command: list[str], run: Path, env: dict[str, str], log_path: Path):
    log = log_path.open("wb")
    proc = subprocess.Popen(command, cwd=run, env=env, stdout=log,
                            stderr=subprocess.STDOUT, start_new_session=True)
    return proc, log


def wait_health(url: str, timeout: int, expected, label: str,
                process: subprocess.Popen | None = None,
                log_path: Path | None = None) -> dict:
    deadline = time.monotonic() + timeout
    last_error = "no response"
    while time.monotonic() < deadline:
        if process is not None and process.poll() is not None:
            tail = ""
            if log_path and log_path.is_file():
                tail = log_path.read_bytes()[-2400:].decode("utf-8", "replace")
            raise RuntimeError(f"{label} exited {process.returncode} before health; "
                               f"last log: {tail[-1800:]}")
        try:
            status, _headers, body = request(url, "/health", timeout=3)
            payload = json.loads(body) if body else {}
            if status == 200 and expected(payload):
                return payload
            last_error = f"HTTP {status}: health readiness conditions not met"
        except (OSError, URLError, TimeoutError, json.JSONDecodeError) as exc:
            last_error = f"{type(exc).__name__}: {exc}"
        time.sleep(1)
    raise TimeoutError(f"{label} did not become ready within {timeout}s ({last_error})")


def start_daemon(launcher: Path, daemon: Path, profile: Path, run: Path,
                 port: int, adapter_url: str):
    policy = run / "daemon-loopback-only.sb"
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-write* (subpath "{run}"))
(allow file-write* (literal "/dev/null"))
(deny file-write* (subpath "/Users/j"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{ADAPTER_PORT}"))
''')
    config = profile / "config.yaml"
    config.write_text(f"strix_enabled: false\nmflux_url: {adapter_url}\n")
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(profile),
           "TMPDIR": str(run), "PERMAGENT_PATH_ROOT": str(profile),
           "MFLUX_URL": adapter_url, "GOOSE_TELEMETRY_ENABLED": "false"}
    return start_process(
        ["/usr/bin/sandbox-exec", "-f", str(policy), "/usr/bin/env",
         f"PERMAGENT_PATH_ROOT={profile}", f"MFLUX_URL={adapter_url}",
         "GOOSE_TELEMETRY_ENABLED=false", str(launcher), "agent", "--host",
         "127.0.0.1", "--port", str(port)],
        run, env, run / "daemon.log")


def stop_daemon(proc, log):
    stop_process(proc)
    if log and not log.closed:
        log.flush()
        log.close()


def process_network_endpoints(proc: subprocess.Popen) -> list[str]:
    """Observe open TCP/UDP endpoints without recording process environment."""
    observed = subprocess.run(
        ["/usr/sbin/lsof", "-nP", "-a", "-p", str(proc.pid), "-iTCP", "-iUDP"],
        capture_output=True, text=True, timeout=5)
    if observed.returncode not in (0, 1):
        return [f"lsof unavailable ({observed.returncode})"]
    # lsof's NAME field can contain spaces around the state marker; retain the
    # complete endpoint while never collecting process environments/arguments.
    return [" ".join(line.split()[8:]) for line in observed.stdout.splitlines()[1:]
            if len(line.split()) > 8]


def last_adapter_generation_event(log_path: Path | None) -> dict | None:
    """Read only the adapter's prompt-free structured generation event."""
    if not log_path or not log_path.is_file():
        return None
    for line in reversed(log_path.read_text(errors="replace").splitlines()):
        marker = "Calendar MFlux adapter: "
        if marker not in line:
            continue
        try:
            event = json.loads(line.split(marker, 1)[1])
        except json.JSONDecodeError:
            continue
        if isinstance(event, dict) and event.get("event") == "calendar_mflux_generation":
            return event
    return None


def last_daemon_fallback_event(log_path: Path | None) -> dict | None:
    """Extract only prompt-free timing/error fields from daemon fallback logs."""
    if not log_path or not log_path.is_file():
        return None
    for line in reversed(log_path.read_text(errors="replace").splitlines()):
        if "mflux unavailable; composing a branded still" not in line:
            continue
        elapsed = re.search(r"\belapsed_ms=(\d+)\b", line)
        error = re.search(r'\berror=(?:"([^"]*)"|([^\s]+))', line)
        return {
            "event": "mflux_compose_fallback",
            "elapsed_ms": int(elapsed.group(1)) if elapsed else None,
            "error": (error.group(1) or error.group(2))[:240] if error else None,
        }
    return None


def verify_mlx_loopback_sandbox(run: Path, server_env: dict) -> tuple[dict, Path]:
    """Preflight the repo's established Metal + loopback Seatbelt profile."""
    spec = importlib.util.spec_from_file_location("split_harness_common", SPLIT_HARNESS)
    if spec is None or spec.loader is None:
        raise RuntimeError("could not load the existing MLX Seatbelt helper")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    policy = module.make_sandbox(run, SCRATCH, SERVER_PORT, ADAPTER_PORT, allow_metal=True)
    try:
        module.verify_mlx_sandbox(policy, SCRATCH / "venv/bin/python", run,
                                  server_env, SERVER_PORT)
        return ({"result": "passed", "network": "loopback allowlist; external denied"}, policy)
    except Exception as exc:
        return ({"result": "failed", "error": f"{type(exc).__name__}: {exc}"}, policy)


def wait_daemon(base: str, token_path: Path, proc: subprocess.Popen) -> str:
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"candidate daemon exited {proc.returncode}")
        if token_path.is_file():
            try:
                token = json.loads(token_path.read_text())["token"]
                status, _headers, _body = request(base, "/status", token, timeout=2)
                if status == 200:
                    return token
            except (OSError, json.JSONDecodeError, KeyError, URLError):
                pass
        time.sleep(0.25)
    raise TimeoutError("candidate daemon did not become ready within 90s")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--expected-daemon-sha256", required=True)
    parser.add_argument("--weights-manifest", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--png-output", type=Path, required=True)
    parser.add_argument("--authorize-inference", action="store_true",
                        help="Required after the owner releases the GPU/model slot.")
    parser.add_argument("--allow-unsandboxed-offline-model", action="store_true",
                        help="Allow only the mfluxible model process to run outside Seatbelt so MLX can access Metal. Its environment is scrubbed, Hub/Transformers are offline, and it binds only 127.0.0.1; network egress is observed, not OS-denied.")
    parser.add_argument("--minimum-free-memory-percent", type=float, default=55)
    parser.add_argument("--minimum-free-disk-gib", type=float, default=10)
    parser.add_argument("--model-startup-timeout", type=int, default=600)
    parser.add_argument("--daemon-sha-old-prefix", default=OLD_DAEMON_SHA)
    args = parser.parse_args()
    if not args.authorize_inference:
        parser.error("model inference is disabled until --authorize-inference is supplied")

    launcher = args.launcher.resolve(strict=True)
    daemon = args.daemon.resolve(strict=True)
    manifest = args.weights_manifest.resolve(strict=True)
    if sha(daemon) != args.expected_daemon_sha256:
        raise SystemExit("refusing to run: candidate daemon SHA does not match expected SHA")
    if sha(daemon).startswith(args.daemon_sha_old_prefix):
        raise SystemExit("refusing to run: daemon is the superseded Calendar build")
    model_evidence = verify_model_cache(manifest)

    before = resource_snapshot()
    if (before["memory_free_percent"] is None
            or before["memory_free_percent"] < args.minimum_free_memory_percent):
        raise SystemExit(f"refusing to start model below memory threshold: {before}")
    minimum_bytes = int(args.minimum_free_disk_gib * 1024**3)
    if before["private_tmp_available_bytes"] < minimum_bytes:
        raise SystemExit(f"refusing to start model below disk threshold: {before}")

    # Do not compete with any already running local model.
    ollama_ps = subprocess.run(["ollama", "ps"], capture_output=True,
                               text=True, timeout=5)
    if ollama_ps.returncode != 0:
        raise SystemExit("could not inspect Ollama resident models; refusing to start")
    if len(ollama_ps.stdout.splitlines()) > 1:
        raise SystemExit("another Ollama model is resident; refusing to start inference")

    # Fixed model and ports; all server and adapter requests stay on loopback.
    server_port = SERVER_PORT
    adapter_port = ADAPTER_PORT
    daemon_port = free_port()
    for port in (server_port, adapter_port, daemon_port):
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", port))
            except OSError as exc:
                raise SystemExit(f"required local port {port} is already occupied") from exc

    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    args.png_output.parent.mkdir(parents=True, exist_ok=True)
    if args.png_output.exists():
        raise SystemExit("refusing to overwrite an existing PNG evidence artifact")
    run = Path(tempfile.mkdtemp(prefix="calendar-neural-e2e-", dir="/private/tmp"))
    profile = run / "profile"
    project_root = run / "synthetic-calendar-project"
    profile.mkdir()
    project_root.mkdir()
    upstream_url = f"http://127.0.0.1:{server_port}"
    adapter_url = f"http://127.0.0.1:{adapter_port}"
    base = f"http://127.0.0.1:{daemon_port}"
    result = {
        "captured_at_utc": datetime.now(timezone.utc).isoformat(),
        "candidate_daemon_sha256": args.expected_daemon_sha256,
        "launcher_sha256": sha(launcher),
        "model_revision": model_evidence["revision"],
        "model_weights_manifest_sha256": model_evidence["weights_manifest_sha256"],
        "model_transformer_index_sha256": model_evidence["transformer_index_sha256"],
        "model_manifest_file_count": model_evidence["verified_file_count"],
        "model_runtime": {"server": model_evidence["mfluxible_version"],
                           "mflux": model_evidence["mflux_version"],
                           "model": "z-image-turbo", "quantize": 4,
                           "offline": True, "server_host": "127.0.0.1",
                           "server_port": server_port},
        "scenario": {"title": SCENE_TITLE, "description": SCENE_DESCRIPTION,
                      "format": "text", "channel": "li",
                      "expected_native_dimensions": [1200, 627],
                      "expected_mflux_canvas_dimensions": [1200, 640]},
        "isolation": {"profile": "disposable temporary profile",
                      "model_network": "pending MLX sandbox preflight",
                      "adapter_network": "loopback-only upstream and Calendar listener",
                      "daemon_network": "loopback-only adapter and daemon listener",
                      "external_posts_or_accounts": False},
        "host_resources_before_model": before,
        "status": "running",
    }

    server_proc = adapter_proc = daemon_proc = None
    server_log = adapter_log = daemon_log = None
    try:
        # The model server is launched only after weights.json and the upstream
        # mfluxible index marker are both present and verified above.
        server_env = {
            "PATH": f"{SCRATCH / 'venv/bin'}:/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": str(run / "server-home"), "TMPDIR": str(run),
            "HF_HOME": str(SCRATCH / "huggingface"),
            "XDG_CACHE_HOME": str(SCRATCH / "cache"),
            "MFLUXIBLE_MODEL_DIR": str(SCRATCH / "cache/mfluxible"),
            "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1",
            "HF_HUB_DISABLE_TELEMETRY": "1", "TOKENIZERS_PARALLELISM": "false",
            "MFLUXIBLE_CONFIG": "none", "MFLUXIBLE_MODEL": "z-image-turbo",
            "MFLUXIBLE_QUANTIZE": "4", "MFLUXIBLE_MLX_CACHE_LIMIT_MB": "1024",
            "MFLUXIBLE_HOST": "127.0.0.1", "MFLUXIBLE_PORT": str(server_port),
        }
        Path(server_env["HOME"]).mkdir()
        server_policy_result, server_policy = verify_mlx_loopback_sandbox(run, server_env)
        result["model_sandbox_preflight"] = server_policy_result
        use_unsandboxed_model = server_policy_result["result"] != "passed"
        if use_unsandboxed_model and not args.allow_unsandboxed_offline_model:
            result["isolation"]["model_network"] = "blocked before model startup: Metal sandbox preflight failed"
            raise RuntimeError("MLX could not pass the established loopback-only Seatbelt preflight: "
                               + server_policy_result.get("error", "unknown failure"))
        result["isolation"]["model_network"] = (
            "ordinary local process after failed Metal sandbox preflight: scrubbed environment, "
            "HF and Transformers offline, server binds only 127.0.0.1; external egress is not OS-denied"
            if use_unsandboxed_model else
            "Metal passed Seatbelt preflight; loopback allowlist, external egress denied by policy")
        server_command = ([str(SCRATCH / "venv/bin/mfluxible-server")]
                          if use_unsandboxed_model else
                          ["/usr/bin/sandbox-exec", "-f", str(server_policy),
                           str(SCRATCH / "venv/bin/mfluxible-server")])
        server_proc, server_log = start_process(
            server_command,
            run, server_env, run / "mfluxible.log")
        server_health = wait_health(
            upstream_url, args.model_startup_timeout,
            lambda p: p.get("version") == "0.9.3"
                and p.get("model_loaded") is True
                and (p.get("model") or {}).get("name") == "z-image-turbo",
            "offline mfluxible model", server_proc, run / "mfluxible.log")
        result["mfluxible_health"] = {
            "version": server_health.get("version"),
            "model_loaded": server_health.get("model_loaded"),
            "model": {key: (server_health.get("model") or {}).get(key)
                      for key in ("name", "repo", "quantize", "default_steps")},
            "memory": server_health.get("memory"),
        }
        result["mfluxible_network_endpoints_after_load"] = process_network_endpoints(server_proc)

        adapter_script = run / "adapter.py"
        adapter_script.write_bytes((Path(__file__).resolve().parents[3] /
                                    "scripts/calendar-mflux-adapter/adapter.py").read_bytes())
        darwin_temp = subprocess.check_output(
            ["/usr/bin/getconf", "DARWIN_USER_TEMP_DIR"], text=True,
            timeout=5).strip().rstrip("/")
        darwin_temp = str(Path(darwin_temp).resolve())
        adapter_policy = run / "adapter-loopback-only.sb"
        adapter_policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-write* (subpath "{run}"))
(allow file-write* (subpath "{darwin_temp}"))
(deny file-write* (subpath "/Users/j"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(allow network-bind (local ip "localhost:{adapter_port}"))
(allow network-inbound (local ip "localhost:{adapter_port}"))
(allow network-outbound (remote ip "localhost:{server_port}"))
''')
        adapter_env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(run),
                       "TMPDIR": str(run), "MFLUX_ADAPTER_PORT": str(adapter_port),
                       "MFLUX_ADAPTER_UPSTREAM_URL": upstream_url,
                       "MFLUX_ADAPTER_EXPECTED_VERSION": "0.9.3",
                       "MFLUX_ADAPTER_MODEL": "z-image-turbo"}
        adapter_proc, adapter_log = start_process(
            ["/usr/bin/sandbox-exec", "-f", str(adapter_policy),
             sys.executable, str(adapter_script)],
            run, adapter_env, run / "adapter.log")
        adapter_health = wait_health(
            adapter_url, 20,
            lambda p: p.get("status") == "ok" and p.get("model") == "z-image-turbo",
            "first-party Calendar adapter")
        result["adapter_health"] = adapter_health

        def boot_daemon():
            nonlocal daemon_proc, daemon_log
            daemon_proc, daemon_log = start_daemon(
                launcher, daemon, profile, run, daemon_port, adapter_url)
            token_path = profile / "secrets/daemon_token.json"
            token = wait_daemon(base, token_path, daemon_proc)
            return token

        token = boot_daemon()
        status, _headers, body = request(base, "/api/projects", token, "POST", {
            "name": "Synthetic Calendar Neural Fixture",
            "slug": f"neural-{run.name[-8:]}",
            "description": "Disposable local image generation acceptance project.",
            "rootPath": str(project_root),
        })
        if status != 201:
            raise RuntimeError(f"synthetic project create returned HTTP {status}")
        project = json.loads(body)
        project_id = project["id"]
        status, _headers, body = request(
            base, f"/api/projects/{project_id}/columns", token)
        if status != 200:
            raise RuntimeError(f"project column read returned HTTP {status}")
        columns = json.loads(body)
        if not columns:
            raise RuntimeError("synthetic project has no Calendar board column")
        status, _headers, body = request(
            base, f"/api/projects/{project_id}/cards", token, "POST", {
                "title": SCENE_TITLE,
                "description": SCENE_DESCRIPTION,
                "cardType": "social_post",
                "columnId": columns[0]["id"],
                "createdBy": "user",
                "metadataJson": {"format": "text", "channel": "li"},
            })
        if status != 201:
            raise RuntimeError(f"ordinary social_post card create returned HTTP {status}")
        card = json.loads(body)
        card_id = card["id"]
        result["card"] = {"id": card_id, "type": "social_post",
                           "format": (card.get("metadataJson") or {}).get("format"),
                           "channel": (card.get("metadataJson") or {}).get("channel"),
                           "created_by": card.get("createdBy")}
        if result["card"]["format"] != "text" or result["card"]["channel"] != "li":
            raise RuntimeError(f"Calendar card did not keep text/li selection: {result['card']}")

        # Async Calendar work outlives the card-create response. The adapter
        # has a 240s upstream cap and the daemon's outer HTTP cap is 270s.
        # Leave room to observe its result before the test's own wall limit.
        generation_started = time.monotonic()
        deadline = generation_started + 300
        ready = None
        while time.monotonic() < deadline:
            status, _headers, body = request(
                base, f"/api/projects/{project_id}/cards/{card_id}", token)
            if status != 200:
                raise RuntimeError(f"Calendar card read returned HTTP {status}")
            ready = json.loads(body)
            metadata = ready.get("metadataJson") or {}
            if metadata.get("mediaStatus") in ("ready", "failed"):
                break
            time.sleep(0.5)
        metadata = ready.get("metadataJson") or {}
        result["calendar_generation_elapsed_ms"] = round(
            (time.monotonic() - generation_started) * 1000)
        result["media_metadata"] = metadata
        if metadata.get("mediaStatus") != "ready":
            raise RuntimeError(f"real model did not publish a ready still: {metadata.get('mediaStatus')}")
        media = next((item for item in metadata.get("media", [])
                      if item.get("kind") == "still"), None)
        if not media:
            raise RuntimeError("ready Calendar card has no still metadata")
        result["media_metadata_summary"] = {
            "source": media.get("source"), "width": media.get("width"),
            "height": media.get("height"), "mime_type": media.get("mimeType"),
            "file": media.get("file"),
        }
        if media.get("source") != "mflux":
            raise RuntimeError(f"Calendar used fallback rather than neural MFlux: {media.get('source')}")
        media_path = f"/api/projects/{project_id}/cards/{card_id}/media/{media['file']}"
        status, headers, image = request(base, media_path, token, timeout=15)
        if status != 200 or headers.get_content_type() != "image/png":
            raise RuntimeError(f"production media route returned HTTP {status} / non-PNG")
        if not image.startswith(b"\x89PNG\r\n\x1a\n") or len(image) < 33:
            raise RuntimeError("production media route did not return decoded PNG bytes")
        dimensions = struct.unpack(">2I", image[16:24])
        if dimensions != (1200, 627):
            raise RuntimeError(f"expected native LinkedIn 1200x627 PNG; got {dimensions}")
        image_sha = hashlib.sha256(image).hexdigest()
        result["first_media_readback"] = {
            "status": status, "content_type": headers.get_content_type(),
            "bytes": len(image), "png_dimensions": list(dimensions),
            "sha256": image_sha,
        }
        result["mfluxible_network_endpoints_after_generation"] = \
            process_network_endpoints(server_proc)

        # Restart only the daemon; the real model server and adapter stay loaded.
        stop_daemon(daemon_proc, daemon_log)
        daemon_proc = daemon_log = None
        token = boot_daemon()
        status, headers, image_after_restart = request(base, media_path, token, timeout=15)
        result["after_daemon_restart"] = {
            "status": status, "content_type": headers.get_content_type(),
            "bytes": len(image_after_restart),
            "sha256": hashlib.sha256(image_after_restart).hexdigest(),
            "byte_identical_to_first_readback": image_after_restart == image,
        }
        if status != 200 or image_after_restart != image:
            raise RuntimeError("PNG readback changed after daemon restart")

        args.png_output.write_bytes(image)
        result["visual_artifact"] = args.png_output.name
        result["host_resources_after_generation"] = resource_snapshot()
        result["status"] = "passed_real_calendar_mflux_generation"
        result["passed"] = True
    except Exception as exc:
        result["status"] = "failed"
        result["passed"] = False
        result["failure"] = f"{type(exc).__name__}: {exc}"
        result["host_resources_at_failure"] = resource_snapshot()
        raise
    finally:
        stop_daemon(daemon_proc, daemon_log)
        stop_process(adapter_proc)
        if adapter_log and not adapter_log.closed:
            adapter_log.flush()
            adapter_log.close()
        stop_process(server_proc, timeout=60)
        if server_log and not server_log.closed:
            server_log.flush()
            server_log.close()
        result["adapter_generation_event"] = last_adapter_generation_event(
            run / "adapter.log" if run.exists() else None)
        result["daemon_compose_fallback_event"] = last_daemon_fallback_event(
            run / "daemon.log" if run.exists() else None)
        result["completed_at_utc"] = datetime.now(timezone.utc).isoformat()
        args.receipt.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
        args.receipt.chmod(0o600)
        import shutil
        shutil.rmtree(run, ignore_errors=True)

    print(json.dumps({"receipt": args.receipt.name,
                      "png": args.png_output.name,
                      "status": result["status"], "passed": result["passed"]}, indent=2))
    if not result.get("passed"):
        raise SystemExit("Calendar real MFlux acceptance failed")


if __name__ == "__main__":
    main()
