#!/usr/bin/env python3
"""Serve one locally provisioned SmolLM2 stage to the owner's Command Center."""
from __future__ import annotations

import argparse
import base64
import binascii
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import select
import socket
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit
from uuid import UUID

from shard_manifest import build_manifest, manifest_sha256

MANIFEST = "b10eb8615b8db89ccb99225bf48fe3cfe6c3d7dfe8f2e0bbcfcc736df5a7294b"
CAPACITY = dict(maxPromptTokens=512, maxOutputTokens=64, maxChunkPositions=8,
                maxActivationBytes=9216, maxInFlightJobs=1)
TTL_SECONDS = 120
MAX_RECENT_JOBS = 128
MAX_BODY = 24576


def integer(value, low, high):
    return type(value) is int and low <= value <= high


class BadRequest(ValueError):
    pass


def validate_job_id(key):
    try:
        if str(UUID(key, version=4)) != key:
            raise ValueError()
    except (ValueError, TypeError, AttributeError):
        raise BadRequest("Invalid job ID.") from None


def lease_expired(job):
    # Wall time includes system sleep. The monotonic limit also survives a
    # backwards clock correction. Neither clock may extend the original grant.
    return time.monotonic() >= job["deadline"] or time.time_ns() >= job["expires_ns"]


class Stage:
    def __init__(self, model_dir, rank):
        import mlx.core as mx
        import numpy as np
        from mlx_lm.utils import load_tokenizer
        from smollm_stage import (MODEL_ID, MODEL_REVISION, EXPECTED_FILE_HASHES,
                                  activate_stage, chat_prompt, load_rank_stage, verify_small_model_files)
        self.rank, self.mx, self.np = rank, mx, np
        self.activate, self.chat_prompt = activate_stage, chat_prompt
        verify_small_model_files(model_dir)
        manifest = build_manifest(model_dir / "model.safetensors", MODEL_ID, MODEL_REVISION,
                                  EXPECTED_FILE_HASHES["model.safetensors"])
        if manifest_sha256(manifest) != MANIFEST:
            raise ValueError("The installed weights do not match the supported stage manifest.")
        self.model, _, _ = load_rank_stage(rank, model_dir, manifest)
        self.head_argmax = None
        if rank == 1:
            @mx.compile
            def _head_argmax(last_hidden):
                normed = self.model.model.norm(last_hidden)
                logits = self.model.model.embed_tokens.as_linear(normed)
                return mx.argmax(logits[0, -1])
            self.head_argmax = _head_argmax
        self.pin = dict(modelId=MODEL_ID, revision=MODEL_REVISION, manifestSha256=MANIFEST)
        self.description = dict(role=f"rank{rank}", model=self.pin, capacity=CAPACITY)
        self.tokenizer = None
        if rank == 0:
            # Load only the authenticated tokenizer files. An adjacent optional
            # template or custom tokenizer module must not override those pins.
            import shutil
            import tempfile
            with tempfile.TemporaryDirectory(prefix="permagent-mesh-tokenizer-") as clean:
                for name in EXPECTED_FILE_HASHES:
                    if name != "model.safetensors":
                        shutil.copyfile(model_dir / name, Path(clean) / name)
                verify_small_model_files(Path(clean))
                config = json.loads((Path(clean) / "config.json").read_text())
                eos = config["eos_token_id"]
                self.tokenizer = load_tokenizer(Path(clean), {"local_files_only": True, "trust_remote_code": False},
                                                eos_token_ids=eos if isinstance(eos, list) else [eos])
        self.job = None
        self.used = {}
        self.admit_after = 0.0

    def expire(self):
        now = time.monotonic()
        if self.job and lease_expired(self.job):
            self.job = None
        self.used = {key: until for key, until in self.used.items() if until > now}

    def close(self, key):
        validate_job_id(key)
        self.expire()
        if self.job and self.job["id"] == key:
            self.job = None
        # The browser can abort /jobs and send /close on a different socket.
        # Remember a close that arrived first for the longest possible lease.
        if key not in self.used:
            until = time.monotonic() + TTL_SECONDS
            if len(self.used) < MAX_RECENT_JOBS:
                self.used[key] = until
            else:
                # Never evict a live ID to make space for another cancellation.
                self.admit_after = until
        return {"closed": True}

    def start(self, data):
        self.expire()
        key = data.get("jobId")
        validate_job_id(key)
        now = time.monotonic()
        if self.job or key in self.used or len(self.used) >= MAX_RECENT_JOBS or now < self.admit_after:
            raise BadRequest("Stage is busy or this job has already been admitted.")
        if data.get("model") != self.pin or data.get("role") != self.description["role"]:
            raise BadRequest("The job is for a different model or layer partition.")
        output, limit, expiry = (data.get(k) for k in ("maxOutputTokens", "maxPromptTokens", "expiresAt"))
        now_ns = time.time_ns()
        now_ms = now_ns // 1_000_000
        if not (integer(limit, 1, 512) and integer(output, 1, 64)
                and integer(expiry, now_ms + 1, now_ms + TTL_SECONDS * 1000)):
            raise BadRequest("Job exceeds this stage's time or token budget.")
        expires_ns = expiry * 1_000_000
        deadline = now + (expires_ns - now_ns) / 1_000_000_000
        prompt_ids = []
        if self.rank == 0:
            prompt = data.get("prompt")
            if not isinstance(prompt, str) or not prompt.strip() or len(prompt) > 4096:
                raise BadRequest("Enter a short text prompt for this job.")
            _, prompt_ids = self.chat_prompt(self.tokenizer, prompt)
            if not 0 < len(prompt_ids) <= limit:
                raise BadRequest(f"Prompt uses {len(prompt_ids)} tokens. This job allows {limit}.")
        elif "prompt" in data:
            raise BadRequest("This stage accepts activations only.")
        self.used[key] = deadline + TTL_SECONDS
        job = dict(id=key, deadline=deadline, expires_ns=expires_ns, limit=limit, output=output,
                   ids=prompt_ids, generated=[], cache=self.model.make_cache(), position=0,
                   sequence=0, prefilled=False, tokens=0, waiting=False)
        if lease_expired(job):
            raise BadRequest("This job expired or was closed.")
        self.job = job
        return {"ready": True}

    def step(self, job_id, data):
        self.expire()
        job = self.job
        if not job or job["id"] != job_id:
            raise BadRequest("This job expired or was closed.")
        seq = job["sequence"]
        if not integer(data.get("sequence"), seq, seq):
            raise BadRequest("Unexpected step sequence. Start a new job.")
        # A partial or invalid step cannot be retried against mutated KV state.
        try:
            result = self.front(job, data) if self.rank == 0 else self.back(job, data)
            if lease_expired(job):
                raise BadRequest("This job expired or was closed.")
        except Exception:
            self.job = None
            raise
        job["sequence"] += 1
        return result

    def front(self, job, data):
        mx = self.mx
        if job["waiting"]:
            token = data.get("tokenId")
            if not integer(token, 0, self.model.args.vocab_size - 1):
                raise BadRequest("Invalid token from the second stage.")
            eos = token in self.tokenizer.eos_token_ids
            if not eos:
                job["generated"].append(token)
            if eos or len(job["generated"]) >= job["output"]:
                answer = self.tokenizer.decode(job["generated"], skip_special_tokens=True)
                self.job = None
                return {"done": True, "answer": answer, "generatedTokens": len(job["generated"])}
            ids = [token]
            phase, final = "decode", False
        else:
            if "tokenId" in data:
                raise BadRequest("A prefill continuation cannot accept a returned token.")
            pos = job["position"]
            ids = job["ids"][pos:pos + 8]
            phase, final = "prefill", pos + len(ids) == len(job["ids"])
        hidden = self.model.model.embed_tokens(mx.array([ids], dtype=mx.int32))
        hidden = self.activate(self.model, hidden, self.model.model.layers, job["cache"])
        bits = self.np.asarray(hidden.view(mx.uint16), dtype="<u2").tobytes()
        want = final or phase == "decode"
        frame = dict(sequence=job["sequence"], phase=phase, positionStart=job["position"],
                     positionCount=len(ids), finalPrefill=final, returnToken=want,
                     hiddenSize=576, dtype="bfloat16", bytes=base64.b64encode(bits).decode("ascii"))
        job["position"] += len(ids)
        job["waiting"] = want
        return {"frame": frame}

    def back(self, job, frame):
        mx = self.mx
        n, pos = frame.get("positionCount"), job["position"]
        final, want = frame.get("finalPrefill"), frame.get("returnToken")
        if not (integer(n, 1, 8) and integer(frame.get("positionStart"), pos, pos)
                and type(final) is bool and type(want) is bool
                and frame.get("dtype") == "bfloat16" and frame.get("hiddenSize") == 576):
            raise BadRequest("Invalid activation dimensions or position.")
        if job["prefilled"]:
            if frame.get("phase") != "decode" or final or not want or n != 1:
                raise BadRequest("Invalid decode frame.")
        elif (frame.get("phase") != "prefill" or final != want or pos + n > job["limit"]
              or (not final and pos + n >= job["limit"])):
            raise BadRequest("Invalid prefill frame.")
        if want and job["tokens"] >= job["output"]:
            raise BadRequest("Output token budget reached.")
        encoded = frame.get("bytes")
        if not isinstance(encoded, str) or len(encoded) != n * 1536:
            raise BadRequest("Invalid activation size.")
        try:
            raw = base64.b64decode(encoded, validate=True)
        except (ValueError, binascii.Error):
            raise BadRequest("Invalid activation encoding.") from None
        if len(raw) != n * 1152:
            raise BadRequest("Invalid activation byte count.")
        bits = self.np.frombuffer(raw, dtype="<u2").reshape(1, n, 576)
        hidden = mx.array(bits).view(mx.bfloat16)
        hidden = self.activate(self.model, hidden, self.model.model.layers, job["cache"])
        job["position"] += n
        if not want:
            # Force the last layer and all KV updates before acknowledging the frame.
            mx.eval(hidden)
            return {"accepted": True}
        if self.head_argmax is not None:
            token = int(self.head_argmax(hidden[:, -1:, :]).item())
        else:
            hidden = self.model.model.norm(hidden[:, -1:, :])
            logits = self.model.model.embed_tokens.as_linear(hidden)
            token = int(mx.argmax(logits[0, -1]).item())
        job["tokens"] += 1
        job["prefilled"] = True
        return {"tokenId": token, "sequence": frame["sequence"]}


class StageHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def setup(self):
        super().setup()
        self.connection.settimeout(3)
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def wait_for_reuse(self):
        # Keep MLX on one thread. While this socket is idle, yield to a
        # different pooled connection rather than blocking /close or /step
        # for the entire keep-alive timeout.
        timeout = self.connection.gettimeout()
        self.connection.setblocking(False)
        try:
            if self.rfile.peek(1):  # Already buffered bytes are invisible to select.
                return True
        finally:
            self.connection.settimeout(timeout)
        ready, _, _ = select.select([self.connection, self.server.socket], [], [], timeout)
        return self.connection in ready

    def handle_one_request(self):
        try:
            if not self.close_connection and not self.wait_for_reuse():
                self.close_connection = True
                return
            self.server.stage.expire()
            super().handle_one_request()
        except ConnectionError:
            # Aborting a fetch can reset the socket before /close arrives.
            self.close_connection = True

    def reply(self, code, value=None, *, cors=False):
        body = b"" if value is None else json.dumps(value, separators=(",", ":")).encode()
        self.send_response(code)
        if cors:
            self.send_header("Access-Control-Allow-Origin", self.server.origin)
            self.send_header("Vary", "Origin")
            self.send_header("Access-Control-Allow-Methods", "POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "authorization, content-type")
            self.send_header("Access-Control-Allow-Private-Network", "true")
            self.send_header("Access-Control-Max-Age", "600")
        self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        if code >= 400:
            self.close_connection = True
        self.end_headers()
        if body:
            self.wfile.write(body)

    def origin_ok(self):
        return (self.headers.get("Host") == f"127.0.0.1:{self.server.server_port}"
                and self.headers.get("Origin") == self.server.origin)

    def do_OPTIONS(self):
        if not self.origin_ok():
            return self.reply(403)
        self.reply(204, cors=True)

    def do_POST(self):
        if not self.origin_ok():
            return self.reply(403)
        auth = self.headers.get("Authorization", "").encode("utf8")
        if not hmac.compare_digest(auth, self.server.auth):
            return self.reply(403, {"error": "The runner connection code has changed."}, cors=True)
        try:
            length = int(self.headers.get("Content-Length", "-1"))
        except ValueError:
            length = -1
        if not 0 < length <= MAX_BODY or self.headers.get_content_type() != "application/json":
            return self.reply(400, {"error": "Invalid JSON request size or type."}, cors=True)
        try:
            value = json.loads(self.rfile.read(length))
            if not isinstance(value, dict):
                raise BadRequest("Expected a JSON object.")
            stage = self.server.stage
            if self.path == "/describe":
                result = stage.description
            elif self.path == "/jobs":
                result = stage.start(value)
            else:
                route = re.fullmatch(r"/jobs/([a-f0-9-]{36})/(step|close)", self.path)
                if not route:
                    return self.reply(404, cors=True)
                job_id, action = route.groups()
                result = stage.step(job_id, value) if action == "step" else stage.close(job_id)
            self.reply(200, result, cors=True)
        except (BadRequest, json.JSONDecodeError, UnicodeDecodeError) as exc:
            self.reply(400, {"error": str(exc) if isinstance(exc, BadRequest) else "Invalid JSON."}, cors=True)
        except (BrokenPipeError, ConnectionResetError, socket.timeout):
            return
        except Exception:
            self.server.stage.job = None
            self.reply(500, {"error": "Local model step failed. Reconnect the runner and try a new job."}, cors=True)


class StageServer(HTTPServer):
    def service_actions(self):
        self.stage.expire()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--role", choices=("rank0", "rank1"), required=True)
    parser.add_argument("--app-origin", required=True, help="Origin printed by the local Command Center connection form")
    args = parser.parse_args()
    parsed = urlsplit(args.app_origin)
    if (parsed.scheme not in {"https", "http", "tauri"} or parsed.hostname not in {"localhost", "127.0.0.1", "::1", "tauri.localhost"}
            or parsed.username or parsed.password or parsed.path or parsed.fragment or parsed.query):
        parser.error("Use the exact origin of your local Command Center.")
    os.environ.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", TOKENIZERS_PARALLELISM="false")
    stage = Stage(args.model_dir.resolve(strict=True), int(args.role[-1]))
    with StageServer(("127.0.0.1", 39841 if args.role == "rank0" else 39842), StageHandler) as server:
        secret = secrets.token_urlsafe(32)
        server.stage, server.origin, server.auth = stage, args.app_origin, ("Bearer " + secret).encode()
        print(f"Runner address  http://127.0.0.1:{server.server_port}\nConnection code  {args.role}.{secret}", flush=True)
        try:
            server.serve_forever(poll_interval=0.5)
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
