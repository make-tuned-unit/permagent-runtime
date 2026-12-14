#!/usr/bin/env python3
"""Verify the actual browser bridge in a compiled macOS desktop review bundle."""
import argparse
import hashlib
import json
import plistlib
import secrets
import socket
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


def fixture_handler(pages, hits):
    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path not in pages:
                self.send_error(404)
                return
            left, right = pages[self.path]
            # Only the rendered DOM has the joined marker.
            body = (
                '<!doctype html><title>Native bridge fixture</title>'
                '<main><p id="receipt"></p></main>'
                f"<script>document.querySelector('p').textContent = '{left}' + '{right}'</script>"
            ).encode()
            hits.append(self.path)
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    return Fixture


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def appkit(pid, action):
    script = """
        ObjC.import('AppKit');
        function run(argv) {
            const app = $.NSRunningApplication.runningApplicationWithProcessIdentifier(Number(argv[0]));
            if (argv[1] === 'hide') app.hide;
            if (argv[1] === 'activate') return app.activateWithOptions(0);
            return JSON.stringify({hidden: app.hidden, active: app.active});
        }
    """
    output = subprocess.check_output(["osascript", "-l", "JavaScript", "-e", script, str(pid), action],
                                     text=True).strip()
    return json.loads(output)


def verify(bundle, root, port, hidden_after_first_read=False, hidden_idle_seconds=2):
    if hidden_idle_seconds < 0:
        raise ValueError("Hidden idle duration must be nonnegative")
    if not root.is_relative_to(Path("/private/tmp")) or root.name != "record-qa-runtime" or not root.is_dir():
        raise ValueError("Supply the review bundle's compiled record-qa-runtime under /private/tmp")
    if not 1024 <= port <= 65535 or port == 3001:
        raise ValueError("Supply the compiled review port")
    with (bundle / "Contents/Info.plist").open("rb") as info:
        bundle_id = plistlib.load(info)["CFBundleIdentifier"]
    if bundle_id != "ai.permagent.record-review-20261007":
        raise ValueError("Expected the dedicated review bundle identifier")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", bundle], check=True)
    with socket.socket() as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("127.0.0.1", port))

    pages = {f"/page-{i}": ("WK-" + secrets.token_hex(6), secrets.token_hex(6)) for i in (1, 2)}
    hits = []
    with ExitStack() as stack:
        scratch = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/private/tmp")))
        home, tmp = scratch / "home", scratch / "tmp"
        home.mkdir()
        tmp.mkdir()
        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), fixture_handler(pages, hits)))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        web_port = server.server_port
        env = {
            "HOME": str(home), "CFFIXED_USER_HOME": str(home), "TMPDIR": str(tmp),
            "LANG": "en_US.UTF-8", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "PERMAGENT_PATH_ROOT": str(root), "PERMAGENT_DISABLE_KEYRING": "1", "RUST_LOG": "info",
        }
        policy = scratch / "qa.sb"
        # Keep non-IP WebKit IPC available while restricting outbound IP connections.
        policy.write_text(
            '(version 1)(allow default)(deny network-outbound (remote ip "*:*"))'
            f'(allow network-outbound (remote ip "localhost:{port}") (remote ip "localhost:{web_port}"))'
            f'(deny file-write* (subpath {json.dumps(str(Path.home().resolve()))}))'
        )
        binaries = bundle / "Contents/MacOS"

        def launch(name, *args):
            log = stack.enter_context((scratch / (name + ".log")).open("wb"))
            proc = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", policy, binaries / name, *args],
                                    env=env, stdout=log, stderr=log)
            stack.callback(stop, proc)
            return proc

        token = None

        use_profile_token = object()

        def request(path, payload=None, *, bearer=use_profile_token):
            headers = {"Content-Type": "application/json"}
            credential = token if bearer is use_profile_token else bearer
            if credential is not None:
                headers["Authorization"] = "Bearer " + credential
            data = None if payload is None else json.dumps(payload).encode()
            req = Request(f"http://127.0.0.1:{port}{path}", data=data, headers=headers)
            try:
                with urlopen(req, timeout=25) as response:
                    raw = response.read()
                    return response.status, json.loads(raw) if raw and path != "/status" else None
            except HTTPError as error:
                return error.code, None

        daemon = launch("permagentd", "agent", "--host", "127.0.0.1", "--port", str(port))
        for _ in range(150):
            if daemon.poll() is not None:
                raise RuntimeError("Packaged daemon exited")
            try:
                if request("/status")[0] == 200:
                    break
            except URLError:
                pass
            time.sleep(.2)
        else:
            raise RuntimeError("Packaged daemon startup timed out")
        token = json.loads((root / "secrets/daemon_token.json").read_text())["token"]
        if request("/config/startup")[1]["config"].get("wizard_complete") is not True:
            status, _ = request("/config/upsert", {"key": "wizard_complete", "value": True, "is_secret": False})
            if status != 200:
                raise RuntimeError(f"Could not configure review workspace ({status})")

        origin = f"http://127.0.0.1:{web_port}"
        navigate, read = "/api/browser/navigate", "/api/browser/content/read"
        control = {navigate: request(navigate, {"url": origin + "/page-1"})[0], read: request(read, {})[0]}
        if set(control.values()) != {503}:
            raise RuntimeError(f"Unexpected listener in isolated control: {control}")
        shell = launch("permagent-app")
        # Wait for the embedded Browser component's own startup requests. The probe
        # never opens a WebSocket or sends a completion on behalf of the frontend.
        started = time.monotonic()
        daemon_log = scratch / "permagentd.log"
        while True:
            if shell.poll() is not None or daemon.poll() is not None:
                raise RuntimeError("Review process exited during startup")
            traffic = daemon_log.read_text(errors="replace")
            if ('path: "/events", status: 101' in traffic
                    and 'path: "/api/browser/tab-sets", status: 200' in traffic):
                break
            if time.monotonic() - started > 60:
                raise RuntimeError("Native Browser did not attach to the review daemon")
            time.sleep(.25)
        startup_ms = round((time.monotonic() - started) * 1000)
        # A directly launched review binary can start behind another application.
        # Activate only this PID, as a user would when opening the desktop app.
        activated = appkit(shell.pid, "activate")
        if not activated:
            raise RuntimeError("macOS could not activate the review window")
        results = []
        for path, parts in pages.items():
            hidden = hidden_after_first_read and bool(results)
            if hidden:
                appkit(shell.pid, "hide")
                deadline = time.monotonic() + 8
                while appkit(shell.pid, "state") != {"hidden": True, "active": False}:
                    if time.monotonic() >= deadline:
                        raise RuntimeError("Review window did not enter the hidden state")
                    time.sleep(.25)
                time.sleep(hidden_idle_seconds)
                before_navigate = appkit(shell.pid, "state")
            url = origin + path
            start = time.monotonic()
            status, ack = request(navigate, {"url": url})
            navigate_ms = round((time.monotonic() - start) * 1000)
            if status != 200:
                raise RuntimeError(f"Navigation failed on {path} (HTTP {status})")
            if not (ack["ok"] and ack["navigation_started"] and ack["requested_url"] == ack["url"] == url
                    and ack["webview_id"] and ack["navigation_generation"] > 0):
                raise RuntimeError(f"Invalid navigation acknowledgement: {ack}")
            if hidden:
                after_navigate = appkit(shell.pid, "state")
            expected = {key: ack[key] for key in ("webview_id", "url", "navigation_generation")}
            start = time.monotonic()
            status, content = request(read, {"expected": expected})
            elapsed = round((time.monotonic() - start) * 1000)
            if not (status == 200 and content["status"] == "ok" and not content["truncated"]
                    and content["title"] == "Native bridge fixture" and content["content"] == "".join(parts)
                    and all(content.get(key) == value for key, value in expected.items()) and path in hits):
                raise RuntimeError(f"Readback mismatch on {path} (HTTP {status})")
            results.append({"navigateHttpStatus": 200, "navigateMs": navigate_ms,
                            "acknowledgement": ack, "readHttpStatus": status,
                            "readMs": elapsed, "expectedContent": "".join(parts), "read": content})
            if hidden:
                states = {"beforeNavigate": before_navigate, "afterNavigate": after_navigate,
                          "afterRead": appkit(shell.pid, "state")}
                results[-1]["appStates"] = states
                if any(state != {"hidden": True, "active": False} for state in states.values()):
                    raise RuntimeError(f"Hidden app changed visibility during navigation or read: {states}")
        auth_controls = {}
        if hidden_after_first_read:
            def refusals(credential):
                statuses = {navigate: request(navigate, {"url": url}, bearer=credential)[0],
                            read: request(read, {"expected": expected}, bearer=credential)[0]}
                if not all(status in (401, 403) for status in statuses.values()):
                    raise RuntimeError(f"Unexpected authorization result: {statuses}")
                return statuses
            auth_controls["unpaired"] = refusals(None)
            pair_status, pair = request("/api/devices/pair", {"name": "Hidden browser QA"})
            if pair_status != 200:
                raise RuntimeError(f"Could not create fixture claim ({pair_status})")
            claim_status, device = request("/pair/claim", {"code": pair["claim_code"]}, bearer=None)
            if claim_status != 200:
                raise RuntimeError(f"Could not claim fixture device ({claim_status})")
            try:
                probe_status, _ = request("/api/projects", bearer=device["token"])
                if probe_status != 200:
                    raise RuntimeError(f"Fixture token was not accepted before revocation ({probe_status})")
            finally:
                revoke_status, _ = request("/api/devices/" + device["device"]["id"] + "/revoke", {})
                if revoke_status not in (200, 204):
                    raise RuntimeError(f"Could not revoke fixture token ({revoke_status})")
            auth_controls["revoked"] = refusals(device["token"])
        digest = {}
        for name in ("permagent-app", "permagentd"):
            with (binaries / name).open("rb") as source:
                digest[name] = hashlib.file_digest(source, "sha256").hexdigest()
        return {
            "bundleId": bundle_id, "binarySha256": digest, "shellClosedHttpStatus": control,
            **({"authorizationControls": auth_controls} if hidden_after_first_read else {}),
            "activationAccepted": activated, "browserReadyWaitMs": startup_ms,
            "frontendEventsHttpStatus": 101, "fixtureGets": hits, "pages": results,
        }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("review_root", type=Path)
    parser.add_argument("review_port", type=int)
    parser.add_argument("--hidden-after-first-read", action="store_true",
                        help="Hide the review shell for the second page and verify authorization controls.")
    parser.add_argument("--hidden-idle-seconds", type=int, default=2,
                        help="Seconds to remain hidden before requesting the next page.")
    args = parser.parse_args()
    print(json.dumps(verify(args.bundle.resolve(), args.review_root.resolve(), args.review_port,
                            args.hidden_after_first_read, args.hidden_idle_seconds), indent=2))
