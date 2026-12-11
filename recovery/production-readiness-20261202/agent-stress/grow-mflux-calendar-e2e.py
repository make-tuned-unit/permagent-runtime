#!/usr/bin/env python3
"""Exercise ordinary Calendar social-post generation through a local MFlux fixture.

The daemon runs under a disposable PERMAGENT_PATH_ROOT and a macOS sandbox that
permits only its own loopback HTTP port plus the mock sidecar port. No external
network, real provider, model runtime, or user profile is used.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
import zlib

SCRATCH = Path("/private/tmp/permagent-20261202-run-data")


def sha(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def png_rgb(width: int, height: int) -> bytes:
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        for x in range(width):
            rows.extend(((x * 37 + y * 11) & 255, (x * 13 + y * 41) & 255,
                         (x * 23 + y * 17) & 255))
    def chunk(kind: bytes, payload: bytes) -> bytes:
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body) & 0xffffffff)
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(rows), level=6))
            + chunk(b"IEND", b""))


def request(base: str, token: str | None, path: str, method="GET", payload=None):
    data = None if payload is None else json.dumps(payload).encode()
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = Request(base + path, data=data, headers=headers, method=method)
    try:
        with urlopen(req, timeout=10) as response:
            body = response.read()
            return response.status, response.headers, body
    except HTTPError as error:
        return error.code, error.headers, error.read()


def decoded_json(body: bytes):
    return json.loads(body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--expected-daemon-sha256")
    parser.add_argument("--daemon", type=Path, default=Path("/private/tmp/permagent-agent-qa-target/debug/permagentd"),
                        help="exact candidate executable used by the launcher")
    parser.add_argument("--mode", choices=("valid", "invalid"), required=True)
    parser.add_argument("--require-fallback", action="store_true",
                         help="return failure unless invalid MFlux output used compose fallback")
    parser.add_argument("--through-adapter", action="store_true",
                        help="exercise the first-party bridge against an mfluxible-shaped fixture")
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--keep-run-dir", action="store_true")
    args = parser.parse_args()
    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix=f"grow-mflux-{args.mode}-", dir=SCRATCH))
    profile = run / "profile"
    project_root = run / "synthetic-calendar-project"
    profile.mkdir()
    project_root.mkdir()
    (profile / "config.yaml").write_text("strix_enabled: false\n")
    daemon_port = free_port()
    sidecar_port = free_port()
    sidecar_base = f"http://127.0.0.1:{sidecar_port}"
    valid_png = png_rgb(1080, 1350) if not args.through_adapter else None
    sidecar_calls: list[dict] = []
    upstream_calls: list[dict] = []
    generated_png_sizes: list[int] = []

    class SidecarHandler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            if self.path == "/health":
                if args.through_adapter:
                    body = json.dumps({"status": "ok", "version": "0.9.3",
                                       "model_loaded": True,
                                       "model": {"name": "z-image-turbo"}}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                else:
                    body = b"ok"
                    self.send_response(200)
                    self.send_header("Content-Type", "text/plain")
            else:
                body = b"not found"
                self.send_response(404)
                self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            request_body = self.rfile.read(length)
            try:
                payload = json.loads(request_body)
            except Exception:
                payload = None
            sidecar_calls.append({"path": self.path, "request": payload})
            expected_path = "/v1/images/generations" if args.through_adapter else "/v1/images/generate"
            if self.path != expected_path:
                self.send_error(404)
                return
            if args.through_adapter:
                upstream_calls.append(payload)
                if args.mode == "valid":
                    canvas_width, canvas_height = map(int, payload["size"].split("x"))
                    generated = png_rgb(canvas_width, canvas_height)
                else:
                    generated = b"not a decoded PNG"
                generated_png_sizes.append(len(generated))
                body = json.dumps({"created": 1, "data": [{
                    "b64_json": base64.b64encode(generated).decode("ascii")
                }]}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
            else:
                body = valid_png if args.mode == "valid" else b"not a decoded PNG"
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    upstream_port = free_port() if args.through_adapter else sidecar_port
    upstream = ThreadingHTTPServer(("127.0.0.1", upstream_port), SidecarHandler)
    upstream_thread = threading.Thread(target=upstream.serve_forever, daemon=True)
    upstream_thread.start()
    adapter_process = None
    adapter_log = None
    if args.through_adapter:
        darwin_temp = subprocess.check_output(
            ["/usr/bin/getconf", "DARWIN_USER_TEMP_DIR"], text=True
        ).strip().rstrip("/")
        darwin_temp = str(Path(darwin_temp).resolve())
        if not darwin_temp.startswith("/private/var/folders/") or not darwin_temp.endswith("/T"):
            raise RuntimeError("unexpected Darwin user temp directory for sips sandbox")
        adapter_sandbox = run / "adapter-loopback-only.sb"
        adapter_sandbox.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-write* (subpath "{run}"))
(allow file-write* (subpath "{darwin_temp}"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(allow network-bind (local ip "localhost:{sidecar_port}"))
(allow network-inbound (local ip "localhost:{sidecar_port}"))
(allow network-outbound (remote ip "localhost:{upstream_port}"))
''')
        adapter_log = (run / "adapter.log").open("wb")
        adapter_env = {"HOME": str(profile), "TMPDIR": str(run),
                       "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
                       "MFLUX_ADAPTER_PORT": str(sidecar_port),
                       "MFLUX_ADAPTER_UPSTREAM_URL": f"http://127.0.0.1:{upstream_port}"}
        adapter_script = run / "adapter.py"
        adapter_script.write_bytes((Path(__file__).resolve().parents[3] / "scripts" /
                                    "calendar-mflux-adapter" / "adapter.py").read_bytes())
        adapter_process = subprocess.Popen(
            ["/usr/bin/sandbox-exec", "-f", str(adapter_sandbox), sys.executable, str(adapter_script)],
            cwd=run, env=adapter_env, stdout=adapter_log, stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        adapter_base = f"http://127.0.0.1:{sidecar_port}"
        ready_deadline = time.monotonic() + 15
        while time.monotonic() < ready_deadline:
            if adapter_process.poll() is not None:
                raise RuntimeError(f"adapter exited {adapter_process.returncode}; see {run / 'adapter.log'}")
            try:
                status, _, _ = request(adapter_base, None, "/health")
                if status == 200:
                    break
            except (OSError, URLError):
                pass
            time.sleep(0.1)
        else:
            raise TimeoutError(f"adapter did not become ready; see {run / 'adapter.log'}")
    (profile / "config.yaml").write_text(
        "strix_enabled: false\n" + f"mflux_url: {sidecar_base}\n"
    )
    sandbox = run / "loopback-only.sb"
    sandbox.write_text(f'''(version 1)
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
(allow network-bind (local ip "localhost:{daemon_port}"))
(allow network-inbound (local ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{sidecar_port}"))
''')

    env = {key: value for key, value in os.environ.items()
           if not any(secret in key.upper() for secret in
                      ("API_KEY", "TOKEN", "SECRET", "CREDENTIAL", "PASSWORD"))
           and not key.upper().startswith(("GOOSE_", "PERMAGENT_", "OPENAI_", "ANTHROPIC_",
                                          "AZURE_", "GEMINI_", "MISTRAL_", "COHERE_",
                                          "GROQ_", "DEEPSEEK_", "OLLAMA_"))}
    env.update({"PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
                "HOME": str(profile), "TMPDIR": str(run),
                "GOOSE_TELEMETRY_ENABLED": "false"})
    base = f"http://127.0.0.1:{daemon_port}"
    log_path = run / "daemon.log"
    log = log_path.open("wb")
    process = subprocess.Popen(
        ["/usr/bin/sandbox-exec", "-f", str(sandbox), "/usr/bin/env",
         f"PERMAGENT_PATH_ROOT={profile}", f"MFLUX_URL={sidecar_base}",
         "GOOSE_TELEMETRY_ENABLED=false", str(args.launcher), "agent",
         "--host", "127.0.0.1", "--port", str(daemon_port)],
        cwd=run, env=env, stdout=log, stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    result = {
        "captured_at_utc": datetime.now(timezone.utc).isoformat(),
        "fixture": ("synthetic Calendar social_post, isolated daemon root, loopback mfluxible-shaped upstream"
                    if args.through_adapter else
                    "synthetic Calendar social_post, isolated daemon root, loopback-only mock MFlux"),
        "mode": args.mode,
        "launcher_sha256": sha(args.launcher),
        "daemon_path": str(args.daemon),
        "daemon_sha256": sha(args.daemon),
        "expected_daemon_sha256": args.expected_daemon_sha256,
        "run_dir": str(run),
        "network": {"sandbox": ("daemon and adapter are loopback-only; adapter can reach only the mock upstream"
                                  if args.through_adapter else
                                  "daemon outbound only to its loopback port and fixture MFlux port"),
                    "sidecar": sidecar_base},
        "fixture_png_bytes": len(valid_png) if valid_png is not None else None,
        "through_first_party_adapter": args.through_adapter,
        "upstream_fixture": f"http://127.0.0.1:{upstream_port}" if args.through_adapter else None,
    }
    try:
        if args.expected_daemon_sha256 and result["daemon_sha256"] != args.expected_daemon_sha256:
            raise RuntimeError("daemon SHA-256 did not match the requested fixture binary")
        token_path = profile / "secrets" / "daemon_token.json"
        deadline = time.monotonic() + 75
        token = None
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"daemon exited {process.returncode}; see {log_path}")
            if token_path.exists():
                try:
                    status, _, _ = request(base, None, "/status")
                except URLError:
                    status = None
                if status == 200:
                    token = json.loads(token_path.read_text())["token"]
                    break
            time.sleep(0.25)
        if not token:
            raise TimeoutError(f"daemon not ready; see {log_path}")

        status, _, body = request(base, token, "/api/projects", "POST", {
            "name": "Synthetic MFlux Calendar Fixture",
            "slug": f"mflux-{run.name[-8:]}",
            "description": "Disposable local image generation fixture.",
            "rootPath": str(project_root),
        })
        if status != 201:
            raise RuntimeError(f"project create returned {status}: {body[:500]!r}")
        project = decoded_json(body)
        project_id = project["id"]
        status, _, body = request(base, token, f"/api/projects/{project_id}/columns")
        if status != 200:
            raise RuntimeError(f"column read returned {status}: {body[:500]!r}")
        columns = decoded_json(body)
        column_id = columns[0]["id"]
        status, _, body = request(base, token, f"/api/projects/{project_id}/cards", "POST", {
            "title": "Synthetic MFlux image fixture",
            "description": "A controlled local sidecar image. No campaign or external post.",
            "cardType": "social_post",
            "columnId": column_id,
            "createdBy": "user",
            "metadataJson": {"format": "text", "channel": "ig"},
        })
        if status != 201:
            raise RuntimeError(f"social_post create returned {status}: {body[:500]!r}")
        card = decoded_json(body)
        card_id = card["id"]
        result.update({"project_id": project_id, "card_id": card_id,
                       "created_metadata": card.get("metadataJson")})

        deadline = time.monotonic() + 45
        ready = None
        while time.monotonic() < deadline:
            status, _, body = request(base, token, f"/api/projects/{project_id}/cards/{card_id}")
            if status != 200:
                raise RuntimeError(f"card read returned {status}: {body[:500]!r}")
            ready = decoded_json(body)
            metadata = ready.get("metadataJson") or {}
            if metadata.get("mediaStatus") in ("ready", "failed"):
                break
            time.sleep(0.25)
        metadata = ready.get("metadataJson") or {}
        result["ready_metadata"] = metadata
        if metadata.get("mediaStatus") != "ready":
            raise RuntimeError(f"media job did not finish ready: {metadata!r}")
        media = next((item for item in metadata.get("media", []) if item.get("kind") == "still"), None)
        if not media:
            raise RuntimeError(f"ready card has no still metadata: {metadata!r}")
        file_path = f"/api/projects/{project_id}/cards/{card_id}/media/{media['file']}"
        status, headers, image_bytes = request(base, token, file_path)
        result["media_readback"] = {"status": status, "content_type": headers.get("Content-Type"),
                                    "bytes": len(image_bytes), "png_signature": image_bytes.startswith(b"\x89PNG\r\n\x1a\n"),
                                    "sha256": hashlib.sha256(image_bytes).hexdigest(),
                                    "path": file_path}
        if status != 200 or headers.get("Content-Type", "").split(";")[0] != "image/png":
            raise RuntimeError("Calendar media route did not return a PNG response")
        if args.mode == "valid":
            if media.get("source") != "mflux" or not image_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
                raise RuntimeError("valid mock still was not published as an MFlux PNG")
            width, height = struct.unpack(">2I", image_bytes[16:24])
            if (width, height) != (1080, 1350):
                raise RuntimeError(f"expected 1080x1350 image, got {width}x{height}")
            result["png_dimensions"] = [width, height]
        else:
            if media.get("source") == "mflux" and not image_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
                result["result"] = "observed_legacy_invalid_payload_published"
            elif media.get("source") == "compose" and image_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
                result["result"] = "passed_invalid_payload_fallback"
            else:
                raise RuntimeError("invalid MFlux payload produced an unexpected card image result")
        result["sidecar_calls"] = sidecar_calls
        result["upstream_calls"] = upstream_calls
        if generated_png_sizes:
            result["fixture_png_bytes"] = generated_png_sizes[0]
        expected_path = "/v1/images/generations" if args.through_adapter else "/v1/images/generate"
        if len(sidecar_calls) != 1 or sidecar_calls[0].get("path") != expected_path:
            raise RuntimeError(f"unexpected mock sidecar request log: {sidecar_calls!r}")
        if args.through_adapter and len(upstream_calls) != 1:
            raise RuntimeError(f"unexpected mfluxible-shaped upstream request log: {upstream_calls!r}")
        if args.through_adapter and upstream_calls[0].get("model") != "z-image-turbo":
            raise RuntimeError(f"adapter did not use the pinned model: {upstream_calls!r}")
        if args.mode == "valid":
            result["result"] = "passed_valid_sidecar_image"
            result["passed"] = True
        elif result["result"] == "passed_invalid_payload_fallback":
            result["passed"] = True
        else:
            result["passed"] = not args.require_fallback
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)
        if adapter_process is not None and adapter_process.poll() is None:
            os.killpg(adapter_process.pid, signal.SIGTERM)
            try:
                adapter_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(adapter_process.pid, signal.SIGKILL)
                adapter_process.wait(timeout=5)
        if adapter_log is not None:
            adapter_log.flush()
            adapter_log.close()
        log.flush()
        log.close()
        upstream.shutdown()
        upstream.server_close()
        upstream_thread.join(timeout=2)
    args.receipt.write_text(json.dumps(result, indent=2) + "\n")
    failed = not result.get("passed", True)
    if not args.keep_run_dir:
        # Keep provenance and response facts, not the daemon's local profile.
        import shutil
        shutil.rmtree(run, ignore_errors=True)
        result["run_dir"] = "removed after receipt"
        args.receipt.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))
    if failed:
        raise SystemExit("invalid sidecar output did not fall back to a composed PNG")


if __name__ == "__main__":
    main()
