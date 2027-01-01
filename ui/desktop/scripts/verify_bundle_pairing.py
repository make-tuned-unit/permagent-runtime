#!/usr/bin/env python3
"""Smoke-test a bundled daemon in an empty, localhost-only macOS profile."""
import argparse
import json
import os
from pathlib import Path
from html.parser import HTMLParser
import signal
import socket
import subprocess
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


def verify(bundle, previous=None, rollback=False):
    if rollback and (previous is None or previous.resolve() == bundle.resolve()):
        raise ValueError('Rollback needs two different application bundles')
    bundle = bundle.resolve()
    with tempfile.TemporaryDirectory(prefix="permagent-release-") as directory:
        root = Path(directory).resolve()
        if rollback:
            applications = root / "Applications"
            applications.mkdir()
            installed = applications / "Permagent.app"
            retained = root / "previous" / "Permagent.app"
            retained.parent.mkdir()
            root = root / "profile"
            root.mkdir()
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

        master = None
        paired_token = None
        project_id = None
        revisions = [previous or bundle, bundle]
        candidate_project = None
        if rollback:
            revisions.append(previous)
        for launch, source in enumerate(revisions):
            executable_app = source.resolve()
            if rollback:
                if launch == 2:
                    installed.rename(applications.parent / "candidate-after-upgrade.app")
                    retained.rename(installed)
                else:
                    incoming = applications.parent / "incoming.app"
                    subprocess.run(["/usr/bin/ditto", executable_app, incoming], check=True)
                    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", incoming],
                                   check=True)
                    if launch == 1:
                        installed.rename(retained)
                    incoming.rename(installed)
                subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", installed],
                               check=True)
                executable_app = installed
            binary = executable_app / "Contents/MacOS/permagentd"
            if not binary.is_file():
                raise RuntimeError("Bundled daemon is missing")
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
                    if source.resolve() == bundle:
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
                    if launch == 0:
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
                        # A paired device may not create projects: the Mac does, the
                        # paired token reads them back.
                        project_id = json.loads(request("/api/projects", master, {
                            "name": "Release smoke workspace",
                        }))["id"]
                    project = json.loads(request("/api/projects/" + project_id, paired_token))
                    if project["name"] != "Release smoke workspace":
                        raise RuntimeError("Paired browser could not recover its saved project")
                    if rollback and launch == 1:
                        candidate_project = json.loads(request("/api/projects", master, {
                            "name": "Candidate-created workspace",
                        }))["id"]
                    if rollback and launch == 2:
                        recovered = json.loads(request("/api/projects/" + candidate_project, paired_token))
                        if recovered["name"] != "Candidate-created workspace":
                            raise RuntimeError("Previous build could not read data created on the candidate")
                finally:
                    if daemon.poll() is None:
                        os.killpg(daemon.pid, signal.SIGTERM)
                        try:
                            daemon.wait(timeout=8)
                        except subprocess.TimeoutExpired:
                            os.killpg(daemon.pid, signal.SIGKILL)
                            daemon.wait()
        if rollback:
            print("Restored the retained app at its isolated installation path.")
            print("Previous daemon recovered the same pairing and both revisions' projects after rollback.")
        print("Bundled browser assets loaded. One-time pairing and saved project survived relaunch.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--previous-app", type=Path,
                        help="Seed the disposable profile using an earlier application bundle.")
    parser.add_argument("--rollback", action="store_true",
                        help="Install both sealed bundles at the same disposable path, then restore the retained app.")
    options = parser.parse_args()
    verify(options.bundle, options.previous_app, options.rollback)
