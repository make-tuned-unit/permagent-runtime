#!/usr/bin/env python3
"""Smoke-test a bundled daemon in an empty, localhost-only macOS profile."""
import json
import os
from pathlib import Path
from html.parser import HTMLParser
import signal
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urljoin, urlsplit
from urllib.request import Request, urlopen


class AppAssets(HTMLParser):
    def __init__(self):
        super().__init__()
        self.scripts = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "script" and attrs.get("type") == "module" and attrs.get("src"):
            self.scripts.append(attrs["src"])


def verify(bundle):
    binary = bundle.resolve() / "Contents/MacOS/permagentd"
    if not binary.is_file():
        raise RuntimeError("Bundled daemon is missing")
    with tempfile.TemporaryDirectory(prefix="permagent-release-") as directory:
        root = Path(directory).resolve()
        env = {"HOME": str(root), "TMPDIR": str(root), "PERMAGENT_PATH_ROOT": str(root),
               "PERMAGENT_DISABLE_KEYRING": "1", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
               "RUST_LOG": "error", "LANG": "en_US.UTF-8"}
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        origin = f"http://127.0.0.1:{port}"
        policy = root / "profile.sb"
        policy.write_text(f'(version 1)(allow default)(deny file-write*)'
                          f'(allow file-write* (subpath "{root}") (literal "/dev/null") (literal "/dev/tty"))'
                          f'(deny network*)(allow network-bind (local ip "localhost:{port}"))'
                          f'(allow network-inbound (local ip "localhost:{port}"))'
                          f'(allow network-outbound (remote ip "localhost:{port}"))')

        def request(path, token=None, body=None):
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = "Bearer " + token
            data = json.dumps(body).encode() if body is not None else None
            with urlopen(Request(origin + path, data=data, headers=headers), timeout=8) as response:
                return response.read()

        paired_token = None
        for launch in range(2):
            command = ["/usr/bin/sandbox-exec", "-f", str(policy), str(binary),
                       "agent", "--host", "127.0.0.1", "--port", str(port)]
            with (root / "daemon.log").open("ab") as log:
                daemon = subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                          stdout=log, stderr=log, start_new_session=True)
                try:
                    deadline = time.monotonic() + 60
                    while time.monotonic() < deadline:
                        if daemon.poll() is not None:
                            raise RuntimeError(f"Packaged daemon exited during startup ({daemon.returncode})")
                        try:
                            request("/status")
                            break
                        except (ConnectionError, URLError):
                            time.sleep(.2)
                    else:
                        raise RuntimeError("Packaged daemon did not become ready")
                    if launch == 0:
                        assets = AppAssets()
                        assets.feed(request("/ui/").decode())
                        if not assets.scripts:
                            raise RuntimeError("Bundle served no browser entry script")
                        for script in assets.scripts:
                            target = urlsplit(urljoin(origin + "/ui/", script))
                            if target.netloc != urlsplit(origin).netloc or not target.path.startswith("/ui/"):
                                raise RuntimeError("Browser entry script resolved outside the bundle")
                            content = request(target.path)
                            if not content or content.lstrip().startswith(b"<"):
                                raise RuntimeError("Browser script is missing or resolved to HTML")
                        master = json.loads((root / "secrets/daemon_token.json").read_text())["token"]
                        claim = json.loads(request("/api/devices/pair", master, {"name": "Release smoke"}))["claim_code"]
                        paired_token = json.loads(request("/pair/claim", body={"code": claim}))["token"]
                        try:
                            request("/pair/claim", body={"code": claim})
                        except HTTPError as exc:
                            if exc.code != 404:
                                raise
                        else:
                            raise RuntimeError("Claim was accepted twice")
                    if not isinstance(json.loads(request("/api/projects", paired_token)), list):
                        raise RuntimeError("Paired browser could not read the workspace")
                finally:
                    if daemon.poll() is None:
                        os.killpg(daemon.pid, signal.SIGTERM)
                        try:
                            daemon.wait(timeout=8)
                        except subprocess.TimeoutExpired:
                            os.killpg(daemon.pid, signal.SIGKILL)
                            daemon.wait()
        print("Bundled page and scripts loaded. One-time pairing and authenticated restart passed.")


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
