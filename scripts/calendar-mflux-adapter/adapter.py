#!/usr/bin/env python3
"""Loopback bridge from Calendar's still API to mfluxible's OpenAI Images API.

This adapter does not install, start, or download a model. The operator runs a
pre-provisioned mfluxible server separately and points this bridge at its
loopback endpoint. Output PNGs are cropped by macOS sips from the next 16px
canvas size to Calendar's exact format dimensions.
"""
from __future__ import annotations

import base64
import binascii
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

MAX_REQUEST_BYTES = 16 * 1024
MAX_PROMPT_CHARS = 8 * 1024
MAX_UPSTREAM_JSON_BYTES = 24 * 1024 * 1024
MAX_PNG_BYTES = 16 * 1024 * 1024
MAX_CANVAS_PIXELS = 2_200_000
# Calendar generations run at 1200x640 or larger. A real Z-Image-Turbo q4
# acceptance reached step 6 of 9 after ~84s on a 16 GiB Apple Silicon host.
# Four minutes leaves room for the remaining steps and final PNG encoding while
# still bounding a stuck local model request. The daemon timeout is longer.
UPSTREAM_TIMEOUT_SECONDS = 240
SIPS_TIMEOUT_SECONDS = 15
PINNED_MFLUXIBLE_VERSION = "0.9.3"
PINNED_MODEL_NAME = "z-image-turbo"
VERSION_PATTERN = re.compile(r"\d+\.\d+\.\d+\Z")
MODEL_PATTERN = re.compile(r"[a-z0-9][a-z0-9-]{0,63}\Z")
INBOUND_IDLE_TIMEOUT_SECONDS = 5
# These are the fixed native Calendar still dimensions. Keep this list aligned
# with crates/goose/src/grow_media/still.rs::dimensions_for.
CALENDAR_DIMENSIONS = frozenset({
    (1080, 1350),
    (1080, 1920),
    (1200, 627),
})

_generation_lock = threading.Lock()


class AdapterError(Exception):
    """A bounded, user-safe generation or configuration failure."""

    def __init__(self, message: str, status: int = 502):
        super().__init__(message)
        self.status = status


def log_generation_result(outcome: str, elapsed_ms: int, error: str | None = None) -> None:
    """Log generation diagnostics without recording user prompt or image data."""
    event = {"event": "calendar_mflux_generation", "outcome": outcome,
             "elapsed_ms": max(0, elapsed_ms)}
    if error:
        event["error"] = error[:240]
    print("Calendar MFlux adapter: " + json.dumps(event, separators=(",", ":")),
          file=sys.stderr, flush=True)


def _parse_loopback_http_url(raw: str) -> tuple[str, int]:
    try:
        parsed = urlsplit(raw)
        if parsed.scheme != "http" or parsed.username or parsed.password:
            raise ValueError
        if parsed.path not in ("", "/") or parsed.query or parsed.fragment:
            raise ValueError
        host = parsed.hostname
        port = parsed.port or 8420
        if host is None or not 1 <= port <= 65535:
            raise ValueError
        address = ipaddress.ip_address(host)
        if not address.is_loopback:
            raise ValueError
        return address.compressed, port
    except (ValueError, TypeError) as exc:
        raise AdapterError("upstream must be an http URL with a numeric loopback address") from exc


def _expected_upstream() -> tuple[str, str]:
    model = os.environ.get("MFLUX_ADAPTER_MODEL", PINNED_MODEL_NAME)
    version = os.environ.get("MFLUX_ADAPTER_EXPECTED_VERSION", PINNED_MFLUXIBLE_VERSION)
    if not MODEL_PATTERN.fullmatch(model):
        raise AdapterError("MFLUX_ADAPTER_MODEL must be a lowercase model key")
    if not VERSION_PATTERN.fullmatch(version):
        raise AdapterError("MFLUX_ADAPTER_EXPECTED_VERSION must be a semantic version")
    return model, version


def _http_request(method: str, path: str, body: bytes | None = None,
                  *, timeout: float | None = None) -> tuple[int, dict[str, str], bytes]:
    if timeout is None:
        timeout = UPSTREAM_TIMEOUT_SECONDS
    host, port = _parse_loopback_http_url(
        os.environ.get("MFLUX_ADAPTER_UPSTREAM_URL", "http://127.0.0.1:8420")
    )
    if len(body or b"") > MAX_REQUEST_BYTES:
        raise AdapterError("upstream request is too large")
    conn: http.client.HTTPConnection
    if ":" in host:
        conn = http.client.HTTPConnection(f"[{host}]", port, timeout=timeout)
    else:
        conn = http.client.HTTPConnection(host, port, timeout=timeout)
    deadline = time.monotonic() + timeout
    try:
        conn.request(method, path, body=body,
                     headers={"Content-Type": "application/json", "Connection": "close"})
        response = conn.getresponse()
        if 300 <= response.status < 400:
            raise AdapterError("upstream redirects are not followed")
        declared = response.getheader("Content-Length")
        if declared:
            try:
                if int(declared) > MAX_UPSTREAM_JSON_BYTES:
                    raise AdapterError("upstream response exceeds the size limit")
            except ValueError as exc:
                raise AdapterError("upstream returned an invalid content length") from exc
        chunks: list[bytes] = []
        size = 0
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AdapterError("upstream request timed out", status=504)
            if conn.sock is not None:
                conn.sock.settimeout(remaining)
            part = response.read(min(64 * 1024, MAX_UPSTREAM_JSON_BYTES + 1 - size))
            if not part:
                break
            size += len(part)
            if size > MAX_UPSTREAM_JSON_BYTES:
                raise AdapterError("upstream response exceeds the size limit")
            chunks.append(part)
        return response.status, {key.lower(): value for key, value in response.getheaders()}, b"".join(chunks)
    except socket.timeout as exc:
        raise AdapterError("upstream request timed out", status=504) from exc
    except (OSError, http.client.HTTPException) as exc:
        raise AdapterError("upstream request failed or timed out") from exc
    finally:
        conn.close()


def _health() -> tuple[str, dict]:
    status, _headers, body = _http_request("GET", "/health", timeout=2)
    if status != 200:
        raise AdapterError(f"upstream health returned HTTP {status}")
    try:
        health = json.loads(body)
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise AdapterError("upstream health was not JSON") from exc
    model = health.get("model")
    name = model.get("name") if isinstance(model, dict) else None
    expected_model, expected_version = _expected_upstream()
    if health.get("version") != expected_version:
        raise AdapterError(f"upstream must be mfluxible {expected_version}")
    if health.get("model_loaded") is not True or name != expected_model:
        raise AdapterError(f"upstream must have {expected_model} loaded")
    return name, health


def _next_multiple_of_16(value: int) -> int:
    return ((value + 15) // 16) * 16


def _png_size(image: bytes) -> tuple[int, int]:
    if len(image) < 33 or image[:8] != b"\x89PNG\r\n\x1a\n" or image[12:16] != b"IHDR":
        raise AdapterError("upstream output is not a PNG")
    width, height = struct.unpack(">II", image[16:24])
    bit_depth, color_type, compression, filtering, interlace = image[24:29]
    if (width < 1 or height < 1 or width * height > MAX_CANVAS_PIXELS
            or bit_depth != 8 or color_type not in (2, 6)
            or compression != 0 or filtering != 0 or interlace not in (0, 1)):
        raise AdapterError("upstream PNG dimensions or encoding are unsupported")
    if len(image) > MAX_PNG_BYTES:
        raise AdapterError("upstream PNG exceeds the size limit")
    return width, height


def _crop_to_calendar_png(image: bytes, width: int, height: int) -> bytes:
    expected_width = _next_multiple_of_16(width)
    expected_height = _next_multiple_of_16(height)
    if _png_size(image) != (expected_width, expected_height):
        raise AdapterError("upstream PNG dimensions do not match the requested generation canvas")
    sips = "/usr/bin/sips"
    if not Path(sips).is_file():
        raise AdapterError("macOS sips image processor is unavailable")
    top = (expected_height - height) // 2
    left = (expected_width - width) // 2
    with tempfile.TemporaryDirectory(prefix="calendar-mflux-") as temp_name:
        temp_dir = Path(temp_name)
        source = temp_dir / "generated.png"
        target = temp_dir / "calendar.png"
        source.write_bytes(image)
        child_env = os.environ.copy()
        child_env["TMPDIR"] = str(temp_dir)
        child_env["HOME"] = str(temp_dir)
        try:
            result = subprocess.run(
                [sips, "--cropToHeightWidth", str(height), str(width),
                 "--cropOffset", str(top), str(left), str(source), "--out", str(target)],
                check=False, capture_output=True, timeout=SIPS_TIMEOUT_SECONDS, env=child_env,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise AdapterError("could not crop the generated PNG") from exc
        if result.returncode != 0 or not target.is_file():
            detail = result.stderr.decode("utf-8", "replace").strip().replace(str(temp_dir), "<temp>")[:240]
            print(f"Calendar MFlux adapter: sips failed ({result.returncode}): {detail}",
                  file=sys.stderr, flush=True)
            raise AdapterError("could not crop the generated PNG")
        output = target.read_bytes()
    if len(output) > MAX_PNG_BYTES or _png_size(output) != (width, height):
        raise AdapterError("cropped PNG failed dimension or size validation")
    return output


def generate_calendar_png(prompt: str, width: int, height: int) -> bytes:
    if (width, height) not in CALENDAR_DIMENSIONS:
        raise AdapterError("unsupported Calendar image dimensions")
    if not isinstance(prompt, str) or not prompt.strip() or len(prompt) > MAX_PROMPT_CHARS:
        raise AdapterError("prompt must contain 1–8192 characters")
    model, _health_payload = _health()
    canvas_width = _next_multiple_of_16(width)
    canvas_height = _next_multiple_of_16(height)
    request_payload = json.dumps({
        "prompt": prompt,
        "model": model,
        "size": f"{canvas_width}x{canvas_height}",
        "n": 1,
        "response_format": "b64_json",
        "stream": False,
    }, separators=(",", ":")).encode("utf-8")
    status, _headers, body = _http_request("POST", "/v1/images/generations", request_payload)
    if status != 200:
        raise AdapterError(f"upstream generation returned HTTP {status}")
    try:
        envelope = json.loads(body)
        if not isinstance(envelope, dict):
            raise ValueError("response envelope is not an object")
        if envelope.get("error"):
            raise AdapterError("upstream generation returned an error")
        items = envelope.get("data")
        if not isinstance(items, list) or not items or not isinstance(items[0], dict):
            raise ValueError("response data is missing")
        image_text = items[0]["b64_json"]
        if not isinstance(image_text, str) or len(image_text) > (MAX_PNG_BYTES * 4 // 3 + 8):
            raise AdapterError("upstream base64 image exceeds the size limit")
        image = base64.b64decode(image_text, validate=True)
    except (json.JSONDecodeError, UnicodeDecodeError, KeyError, IndexError, TypeError, ValueError,
            binascii.Error) as exc:
        raise AdapterError("upstream generation response did not contain a valid image") from exc
    return _crop_to_calendar_png(image, width, height)


class AdapterHandler(BaseHTTPRequestHandler):
    server_version = "CalendarMFluxAdapter/1"
    protocol_version = "HTTP/1.1"

    def log_message(self, _format, *_args):
        # Do not log prompts, generated media, or temporary paths.
        pass

    def _reply(self, status: int, content_type: str, body: bytes):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def _error(self, status: int, message: str):
        print(f"Calendar MFlux adapter: HTTP {status}: {message}", file=sys.stderr, flush=True)
        self._reply(status, "application/json", json.dumps({"error": message}).encode())

    def _check_local_request(self) -> bool:
        expected_host = f"127.0.0.1:{self.server.server_port}"
        if self.headers.get("Host") != expected_host:
            self._error(421, "request Host must match the numeric loopback listener")
            return False
        origin = self.headers.get("Origin")
        if origin is not None and origin != f"http://{expected_host}":
            self._error(403, "browser Origin is not allowed")
            return False
        return True

    def do_GET(self):
        if not self._check_local_request():
            return
        if self.path != "/health":
            self._error(404, "not found")
            return
        try:
            model, _ = _health()
        except AdapterError as exc:
            self._error(503, str(exc))
            return
        self._reply(200, "application/json", json.dumps({
            "status": "ok", "model": model, "adapter": "calendar-mflux"
        }).encode())

    def do_POST(self):
        if not self._check_local_request():
            return
        if self.path != "/v1/images/generate":
            self._error(404, "not found")
            return
        if self.headers.get_content_type() != "application/json":
            self._error(415, "Content-Type must be application/json")
            return
        if not _generation_lock.acquire(blocking=False):
            self._error(429, "another image generation is in progress")
            return
        started = time.monotonic()
        outcome = "failed"
        failure = None
        try:
            try:
                length = int(self.headers.get("Content-Length", "-1"))
            except ValueError:
                self._error(400, "invalid content length")
                return
            if length < 1 or length > MAX_REQUEST_BYTES:
                self._error(413, "request body exceeds the size limit")
                return
            try:
                payload = json.loads(self.rfile.read(length))
                if not isinstance(payload, dict):
                    raise ValueError
                width = payload.get("width")
                height = payload.get("height")
                if isinstance(width, bool) or not isinstance(width, int):
                    raise ValueError
                if isinstance(height, bool) or not isinstance(height, int):
                    raise ValueError
                prompt = payload.get("prompt")
                if (width, height) not in CALENDAR_DIMENSIONS:
                    self._error(400, "unsupported Calendar image dimensions")
                    return
                if not isinstance(prompt, str) or not prompt.strip() or len(prompt) > MAX_PROMPT_CHARS:
                    self._error(400, "prompt must contain 1–8192 characters")
                    return
                image = generate_calendar_png(prompt, width, height)
                outcome = "ready"
            except AdapterError as exc:
                failure = str(exc)
                self._error(exc.status, str(exc))
                return
            except (ValueError, json.JSONDecodeError, UnicodeDecodeError):
                self._error(400, "expected JSON prompt, width, and height")
                return
            self._reply(200, "image/png", image)
        finally:
            log_generation_result(outcome, round((time.monotonic() - started) * 1000), failure)
            _generation_lock.release()


class LoopbackServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    inbound_idle_timeout = INBOUND_IDLE_TIMEOUT_SECONDS

    def get_request(self):
        request, address = super().get_request()
        request.settimeout(self.inbound_idle_timeout)
        return request, address

    def handle_error(self, _request, _client_address):
        # Slow or abandoned local requests are closed without exposing a traceback.
        pass


def main() -> None:
    if not Path("/usr/bin/sips").is_file():
        raise SystemExit("This adapter requires macOS /usr/bin/sips")
    _parse_loopback_http_url(os.environ.get(
        "MFLUX_ADAPTER_UPSTREAM_URL", "http://127.0.0.1:8420"))
    _expected_upstream()
    try:
        port = int(os.environ.get("MFLUX_ADAPTER_PORT", "7861"))
    except ValueError as exc:
        raise SystemExit("MFLUX_ADAPTER_PORT must be an integer") from exc
    if not 1 <= port <= 65535:
        raise SystemExit("MFLUX_ADAPTER_PORT must be between 1 and 65535")
    server = LoopbackServer(("127.0.0.1", port), AdapterHandler)
    print(f"Calendar MFlux adapter listening on http://127.0.0.1:{port}", flush=True)
    try:
        server.serve_forever(poll_interval=0.25)
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
