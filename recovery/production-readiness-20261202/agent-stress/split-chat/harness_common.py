"""Shared local daemon/provider harness for both pinned MLX fixtures."""
from __future__ import annotations

import hashlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[5]
HERE = Path(__file__).resolve().parent
FIXED_PROMPT = "What is 2 + 2? Answer with one number."
SPLIT_PORT_BASE = 36740
SPLIT_PORT_COUNT = 12
TIMEOUT_SECONDS = 180


def sha_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def request(base: str, path: str, token: str | None = None, method: str = "GET",
            body: dict | None = None, timeout: int = 30):
    headers = {}
    data = None
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if body is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            raw = response.read()
            if not raw:
                payload = None
            else:
                try:
                    payload = json.loads(raw)
                except json.JSONDecodeError:
                    # The daemon's bare /status liveness route is text/plain.
                    payload = raw.decode("utf-8", errors="replace")
            return response.status, payload
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            payload = json.loads(raw) if raw else None
        except json.JSONDecodeError:
            payload = raw.decode("utf-8", errors="replace")
        return error.code, payload


def must(ok: bool, message: str) -> None:
    if not ok:
        raise RuntimeError(message)


def stop_group(process: subprocess.Popen | None) -> None:
    if process is None or process.poll() is not None:
        return
    os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(timeout=12)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)


def read_session_events(base: str, session_id: str, token: str, timeout: int = 60) -> list[dict]:
    deadline = time.monotonic() + timeout
    connection = http.client.HTTPConnection("127.0.0.1", int(urllib.parse.urlparse(base).port), timeout=timeout)
    path = f"/sessions/{urllib.parse.quote(session_id)}/events?token={urllib.parse.quote(token)}"
    connection.request("GET", path, headers={"Accept": "text/event-stream"})
    response = connection.getresponse()
    if response.status != 200:
        body = response.read(2000).decode("utf-8", errors="replace")
        connection.close()
        raise RuntimeError(f"session event stream returned HTTP {response.status}: {body}")
    events: list[dict] = []
    data_lines: list[str] = []
    try:
        while time.monotonic() < deadline:
            line = response.readline()
            if not line:
                break
            text = line.decode("utf-8", errors="replace").rstrip("\r\n")
            if not text:
                if data_lines:
                    payload = json.loads("\n".join(data_lines))
                    events.append(payload)
                    if payload.get("type") in {"Finish", "Error"}:
                        return events
                    data_lines.clear()
            elif text.startswith("data:"):
                data_lines.append(text[5:].lstrip())
        raise RuntimeError("session reply did not produce a terminal SSE event before timeout")
    finally:
        connection.close()


def make_sandbox(run_root: Path, model_root: Path, daemon_port: int, adapter_port: int,
                 allow_metal: bool = False) -> Path:
    ports = {daemon_port, adapter_port, *range(SPLIT_PORT_BASE, SPLIT_PORT_BASE + SPLIT_PORT_COUNT)}
    network = "\n".join(
        f'(allow network-bind (local ip "localhost:{port}"))\n'
        f'(allow network-inbound (local ip "localhost:{port}"))\n'
        f'(allow network-outbound (remote ip "localhost:{port}"))'
        for port in sorted(ports)
    )
    profile = run_root / "loopback-only.sb"
    platform_device_access = "(allow iokit-open)\n" if allow_metal else ""
    base_policy = "(allow default)\n" if allow_metal else "(deny default)\n"
    mlx_fences = (
        '(deny file-read* (subpath "/Users/j"))\n'
        '(deny file-write* (subpath "/Users/j"))\n'
        '(deny network-outbound)\n'
        '(deny network-inbound)\n'
        '(deny network-bind)\n'
        if allow_metal else ""
    )
    profile.write_text(f'''(version 1)
{base_policy}
(allow file-read*)
(deny file-read* (subpath "/Users/j"))
(allow file-read* (subpath "{model_root}"))
(allow file-read* (subpath "{run_root}"))
(allow file-write* (subpath "{run_root}"))
(allow file-write* (literal "/dev/null"))
(deny file-write* (subpath "/Users/j"))
{mlx_fences}
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
{platform_device_access}
{network}
''')
    return profile


def verify_mlx_sandbox(policy: Path, python: Path, run_root: Path, env: dict,
                       local_port: int) -> None:
    """Check representative Metal math, allowed loopback and denied nonlocal connect."""
    probe = r'''import errno, socket, mlx.core as mx
x = mx.array([[1.0, 2.0], [3.0, 4.0]])
y = mx.softmax(mx.matmul(x, x), axis=-1); mx.eval(y)
rows = y.tolist()
assert len(rows) == 2 and all(abs(sum(row) - 1.0) < 1e-5 for row in rows), rows
s = socket.create_connection(("127.0.0.1", int(__import__("os").environ["MESH_PROBE_PORT"])), timeout=2); s.close()
try:
    socket.create_connection(("203.0.113.1", 9), timeout=0.5)
except OSError as error:
    if error.errno not in (errno.EPERM, errno.EACCES): raise
else:
    raise RuntimeError("nonlocal network connect unexpectedly succeeded")
print("metal_matmul_softmax=ok loopback=ok nonlocal_connect=denied")'''
    env = dict(env, MESH_PROBE_PORT=str(local_port))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", local_port))
        listener.listen(1)
        listener.settimeout(3)
        command = ["/usr/bin/sandbox-exec", "-f", str(policy), str(python), "-c", probe]
        result = subprocess.run(command, cwd=run_root, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, timeout=30, check=False)
        if result.returncode != 0 or b"metal_matmul_softmax=ok loopback=ok nonlocal_connect=denied" not in result.stdout:
            raise RuntimeError("MLX network-fence probe failed before model load: "
                               + result.stderr.decode("utf-8", errors="replace")[-1200:])
        try:
            accepted, _ = listener.accept()
            accepted.close()
        except TimeoutError as error:
            raise RuntimeError("sandboxed MLX process could not connect to the allowed loopback listener") from error


def wait_http(url: str, process: subprocess.Popen, timeout: int, label: str) -> dict:
    deadline = time.monotonic() + timeout
    last = "not ready"
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"{label} exited early with code {process.returncode}")
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return json.loads(response.read())
                last = f"HTTP {response.status}"
        except Exception as error:
            last = type(error).__name__
        time.sleep(0.25)
    raise RuntimeError(f"{label} failed to become ready ({last})")


def assistant_text(session: dict) -> tuple[str, int]:
    conversation = session.get("conversation")
    if not isinstance(conversation, list):
        raise RuntimeError("session readback did not include conversation history")
    last_user = max((index for index, message in enumerate(conversation)
                     if message.get("role") == "user"), default=-1)
    messages = [message for message in conversation[last_user + 1:]
                if message.get("role") == "assistant"]
    parts = []
    for message in messages:
        for content in message.get("content", []):
            if content.get("type") == "text" and isinstance(content.get("text"), str):
                parts.append(content["text"])
    if not parts:
        raise RuntimeError("persisted session has no assistant text after the fixed user prompt")
    return "\n".join(parts), len(messages)


def disable_optional_extensions(base: str, token: str) -> int:
    """Keep the disposable test profile in text-only Chat mode."""
    status, response = request(base, "/config/extensions", token)
    must(status == 200 and isinstance(response, dict)
         and isinstance(response.get("extensions"), list),
         f"could not list profile extensions for text-only setup: HTTP {status}")
    disabled = 0
    for extension in response["extensions"]:
        if extension.get("enabled") is not True:
            continue
        name = extension.get("name")
        if not isinstance(name, str) or not name:
            continue
        config = {key: value for key, value in extension.items() if key != "enabled"}
        status, _ = request(base, "/config/extensions", token, "POST",
                            {"name": name, "enabled": False, "config": config})
        must(status == 200, f"could not disable optional extension in isolated profile: HTTP {status}")
        disabled += 1
    return disabled
