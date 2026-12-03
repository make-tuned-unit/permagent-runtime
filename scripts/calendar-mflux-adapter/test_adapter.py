from __future__ import annotations

import base64
import importlib.util
import json
import os
from pathlib import Path
import struct
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import zlib
import socket
from io import StringIO
from contextlib import redirect_stderr


HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("calendar_mflux_adapter", HERE / "adapter.py")
adapter = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(adapter)


def png_rgb(width: int, height: int) -> bytes:
    row = bytearray([0])
    for x in range(width):
        row.extend(((x * 37) & 255, (x * 13) & 255, (x * 23) & 255))
    rows = bytes(row) * height

    def chunk(kind: bytes, payload: bytes) -> bytes:
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, level=6))
            + chunk(b"IEND", b""))


class FixtureUpstream(BaseHTTPRequestHandler):
    calls: list[dict] = []
    mode = "valid"
    version = "0.9.3"
    model_name = "z-image-turbo"

    def log_message(self, *_args):
        pass

    def _reply(self, status, body):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except BrokenPipeError:
            pass

    def do_GET(self):
        self._reply(200, json.dumps({
            "status": "ok", "version": self.version, "model_loaded": True,
            "model": {"name": self.model_name},
        }).encode())

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        payload = json.loads(self.rfile.read(length))
        self.calls.append(payload)
        if self.mode == "error":
            self._reply(500, b'{"error":{"message":"fixture failure"}}')
            return
        if self.mode == "delay":
            time.sleep(0.3)
        if self.mode == "malformed":
            self._reply(200, b"[]")
            return
        width, height = map(int, payload["size"].split("x"))
        image = png_rgb(width, height) if self.mode == "valid" else b"not an image"
        self._reply(200, json.dumps({
            "created": 1,
            "data": [{"b64_json": base64.b64encode(image).decode("ascii")}],
        }).encode())


class CalendarMFluxAdapterTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.upstream = ThreadingHTTPServer(("127.0.0.1", 0), FixtureUpstream)
        cls.upstream_thread = threading.Thread(target=cls.upstream.serve_forever, daemon=True)
        cls.upstream_thread.start()
        cls.adapter_server = adapter.LoopbackServer(("127.0.0.1", 0), adapter.AdapterHandler)
        cls.adapter_thread = threading.Thread(target=cls.adapter_server.serve_forever, daemon=True)
        cls.adapter_thread.start()
        cls.base = f"http://127.0.0.1:{cls.adapter_server.server_port}"
        cls.adapter_server.inbound_idle_timeout = 0.25
        os.environ["MFLUX_ADAPTER_UPSTREAM_URL"] = f"http://127.0.0.1:{cls.upstream.server_port}"

    @classmethod
    def tearDownClass(cls):
        cls.adapter_server.shutdown()
        cls.adapter_server.server_close()
        cls.adapter_thread.join(timeout=2)
        cls.upstream.shutdown()
        cls.upstream.server_close()
        cls.upstream_thread.join(timeout=2)
        os.environ.pop("MFLUX_ADAPTER_UPSTREAM_URL", None)

    def setUp(self):
        FixtureUpstream.calls.clear()
        FixtureUpstream.mode = "valid"
        FixtureUpstream.version = "0.9.3"
        FixtureUpstream.model_name = "z-image-turbo"

    def get(self, path):
        try:
            with urlopen(self.base + path, timeout=5) as response:
                return response.status, response.headers, response.read()
        except HTTPError as error:
            with error:
                return error.code, error.headers, error.read()

    def post(self, path, body):
        return self.post_bytes(path, json.dumps(body).encode(), {"Content-Type": "application/json"})

    def post_bytes(self, path, body: bytes, headers: dict[str, str]):
        request = Request(self.base + path, data=body, headers=headers, method="POST")
        try:
            with urlopen(request, timeout=15) as response:
                return response.status, response.headers, response.read()
        except HTTPError as error:
            with error:
                return error.code, error.headers, error.read()

    def test_calendar_dimensions_forward_ceil_to_sixteen_then_crop_exact(self):
        cases = (
            ((1080, 1350), "1088x1360"),
            ((1080, 1920), "1088x1920"),
            ((1200, 627), "1200x640"),
        )
        for (width, height), expected_canvas in cases:
            with self.subTest(dimensions=(width, height)):
                status, headers, body = self.post("/v1/images/generate", {
                    "prompt": "Synthetic fixture image",
                    "width": width,
                    "height": height,
                })
                self.assertEqual(status, 200)
                self.assertEqual(headers.get_content_type(), "image/png")
                self.assertEqual(adapter._png_size(body), (width, height))
                self.assertEqual(FixtureUpstream.calls[-1]["size"], expected_canvas)
                self.assertEqual(FixtureUpstream.calls[-1]["model"], "z-image-turbo")
                self.assertEqual(FixtureUpstream.calls[-1]["response_format"], "b64_json")

    def test_health_proves_upstream_model_ready(self):
        status, _headers, body = self.get("/health")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["model"], "z-image-turbo")

    def test_rejects_unpinned_model_service(self):
        FixtureUpstream.version = "0.9.2"
        status, _headers, body = self.get("/health")
        self.assertEqual(status, 503)
        self.assertIn(b"mfluxible 0.9.3", body)

    def test_upstream_timeout_is_bounded_and_reported(self):
        FixtureUpstream.mode = "delay"
        old_timeout = adapter.UPSTREAM_TIMEOUT_SECONDS
        adapter.UPSTREAM_TIMEOUT_SECONDS = 0.05
        try:
            status, _headers, body = self.post("/v1/images/generate", {
                "prompt": "Synthetic fixture image", "width": 1080, "height": 1350,
            })
        finally:
            adapter.UPSTREAM_TIMEOUT_SECONDS = old_timeout
        self.assertEqual(status, 504)
        self.assertIn(b"timed out", body)

    def test_default_upstream_deadline_covers_measured_nine_step_window(self):
        # Real Z-Image-Turbo reached step 6 at ~84s on a 16 GiB host; keep a
        # bounded four-minute request window without changing model settings.
        self.assertEqual(adapter.UPSTREAM_TIMEOUT_SECONDS, 240)

    def test_generation_diagnostic_has_timing_and_error_but_never_prompt(self):
        private_prompt = "synthetic-only prompt marker must not be logged"
        output = StringIO()
        with redirect_stderr(output):
            adapter.log_generation_result("failed", 240001, "upstream request timed out")
        line = output.getvalue()
        self.assertIn('"elapsed_ms":240001', line)
        self.assertIn("upstream request timed out", line)
        self.assertNotIn(private_prompt, line)

    def test_rejects_unapproved_dimensions_before_generation(self):
        status, _headers, body = self.post("/v1/images/generate", {
            "prompt": "No arbitrary canvas", "width": 512, "height": 512,
        })
        self.assertEqual(status, 400)
        self.assertIn(b"unsupported Calendar image dimensions", body)
        self.assertEqual(FixtureUpstream.calls, [])

    def test_invalid_upstream_image_fails_closed_for_calendar_fallback(self):
        FixtureUpstream.mode = "invalid"
        status, _headers, body = self.post("/v1/images/generate", {
            "prompt": "Synthetic fixture image", "width": 1080, "height": 1350,
        })
        self.assertEqual(status, 502)
        self.assertIn(b"not a PNG", body)

    def test_malformed_upstream_envelope_fails_closed(self):
        FixtureUpstream.mode = "malformed"
        status, _headers, body = self.post("/v1/images/generate", {
            "prompt": "Synthetic fixture image", "width": 1080, "height": 1350,
        })
        self.assertEqual(status, 502)
        self.assertIn(b"valid image", body)

    def test_refuses_non_loopback_upstream(self):
        with self.assertRaises(adapter.AdapterError):
            adapter._parse_loopback_http_url("http://example.com:8420")

    def test_rejects_simple_text_post_without_upstream_work(self):
        status, _headers, body = self.post_bytes(
            "/v1/images/generate",
            b'{"prompt":"no simple request","width":1080,"height":1350}',
            {"Content-Type": "text/plain"},
        )
        self.assertEqual(status, 415)
        self.assertIn(b"application/json", body)
        self.assertEqual(FixtureUpstream.calls, [])

    def test_rejects_foreign_browser_origin(self):
        status, _headers, body = self.post_bytes(
            "/v1/images/generate",
            b'{"prompt":"no foreign origin","width":1080,"height":1350}',
            {"Content-Type": "application/json", "Origin": "http://evil.example"},
        )
        self.assertEqual(status, 403)
        self.assertIn(b"Origin", body)
        self.assertEqual(FixtureUpstream.calls, [])

    def test_rejects_host_header_rebinding(self):
        status, _headers, body = self.post_bytes(
            "/v1/images/generate",
            b'{"prompt":"no mismatched host","width":1080,"height":1350}',
            {"Content-Type": "application/json", "Host": "127.0.0.1:1"},
        )
        self.assertEqual(status, 421)
        self.assertIn(b"Host", body)
        self.assertEqual(FixtureUpstream.calls, [])

    def test_operator_can_select_an_installed_compatible_model_and_version(self):
        FixtureUpstream.version = "0.9.2"
        FixtureUpstream.model_name = "flux-schnell"
        with patch.dict(os.environ, {
            "MFLUX_ADAPTER_EXPECTED_VERSION": "0.9.2",
            "MFLUX_ADAPTER_MODEL": "flux-schnell",
        }):
            status, _headers, body = self.get("/health")
            self.assertEqual(status, 200, body)
            status, _headers, image = self.post("/v1/images/generate", {
                "prompt": "Synthetic fixture image", "width": 1080, "height": 1350,
                "model": "http-client-cannot-override-this",
            })
        self.assertEqual(status, 200)
        self.assertEqual(adapter._png_size(image), (1080, 1350))
        self.assertEqual(FixtureUpstream.calls[-1]["model"], "flux-schnell")

    def test_idle_inbound_request_is_closed(self):
        with socket.create_connection(self.adapter_server.server_address, timeout=2) as client:
            client.settimeout(2)
            client.sendall(b"GET /health HTTP/1.1\r\n")
            self.assertEqual(client.recv(1), b"")


if __name__ == "__main__":
    unittest.main()
