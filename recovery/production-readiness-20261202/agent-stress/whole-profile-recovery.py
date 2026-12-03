#!/usr/bin/env python3
"""Cold recovery through the daemon CLI and a restarted, isolated HTTP profile on macOS."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import time
from urllib.error import URLError
from urllib.request import Request, urlopen

common = runpy.run_path(str(Path(__file__).with_name("onboarding-coach-local-e2e.py")))
DATABASES = ("spectral/permagent.db", "brain/memory.db", "brain/recognition.db", "brain/graph.sqlite")


def run(daemon, dylibs, root):
    candidate_sha256 = common["sha"](daemon)
    profile = root / "profile"
    profile.mkdir()
    home = root / "home"
    home.mkdir()
    (profile / "config.yaml").write_text("strix_enabled: false\n")
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(root),
           "PERMAGENT_PATH_ROOT": str(profile), "PERMAGENT_DISABLE_KEYRING": "1",
           "GOOSE_TELEMETRY_ENABLED": "false"}
    port = common["free_port"]()
    base = f"http://127.0.0.1:{port}"
    policy = root / "loopback.sb"
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "{Path.home() / ".permagent"}"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))
(allow process-fork) (allow process-exec*) (allow signal) (allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}"))
''')
    command = ["/usr/bin/sandbox-exec", "-f", str(policy), "/usr/bin/env",
               "DYLD_LIBRARY_PATH=" + str(dylibs), str(daemon)]
    process = None
    token_file = profile / "secrets/daemon_token.json"

    def start():
        nonlocal process
        with (root / "daemon.log").open("ab") as log:
            process = subprocess.Popen([*command, "agent", "--host", "127.0.0.1", "--port", str(port)],
                                       cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                       start_new_session=True)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"daemon exited with {process.returncode}")
            try:
                if token_file.exists() and common["api"](base, "/status", timeout=2)[0] == 200:
                    return json.loads(token_file.read_text())["token"]
            except (OSError, URLError):
                pass
            time.sleep(.25)
        raise RuntimeError("timed out waiting for the isolated daemon")

    def api(path, body=None):
        status, value = common["api"](base, path, token, "POST" if body is not None else "GET", body)
        if status != 200:
            raise RuntimeError(f"{path} returned HTTP {status}")
        return value

    backup = root / "recovery"
    try:
        token = start()
        session = api("/api/sessions", {"workingDir": str(root)})["id"]
        api("/config/upsert", {"key": "profile_recovery_fixture", "value": "persisted", "is_secret": False})
        attachment = bytes(range(256)) + b"\x00cold recovery"
        body = (b"--cold\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.bin\"\r\n"
                b"Content-Type: application/octet-stream\r\n\r\n" + attachment + b"\r\n--cold--\r\n")
        request = Request(f"{base}/api/sessions/{session}/upload", data=body,
                          headers={"Authorization": "Bearer " + token,
                                   "Content-Type": "multipart/form-data; boundary=cold"})
        with urlopen(request, timeout=20) as response:
            attachment_id = json.load(response)["attachments"][0]["id"]

        def invoke(action, *, check=True):
            return subprocess.run([*command, action, str(backup)], cwd=root, env=env,
                                  capture_output=True, text=True, check=check, timeout=90)

        refusal = invoke("profile-backup", check=False)
        assert refusal.returncode != 0 and "stop the daemon" in refusal.stderr and not backup.exists()
        common["stop_group"](process)
        files = [*DATABASES, "config.yaml", f"uploads/{session}/{attachment_id}/{attachment_id}"]
        before = {name: common["sha"](profile / name) for name in files}
        invoke("profile-backup")
        profile.rename(root / "original")
        invoke("profile-restore")
        assert all(common["sha"](profile / name) == digest for name, digest in before.items())
        assert start() == token
        assert api("/config/read", {"key": "profile_recovery_fixture", "is_secret": False}) == "persisted"
        assert api(f"/api/sessions/{session}")["id"] == session
        download = Request(f"{base}/api/sessions/{session}/attachments/{attachment_id}",
                           headers={"Authorization": "Bearer " + token})
        with urlopen(download, timeout=20) as response:
            assert response.status == 200 and response.read() == attachment
        assert common["sha"](daemon) == candidate_sha256
        return {"candidateSha256": candidate_sha256, "platform": "macOS",
                "backupAndRestore": ["permagentd profile-backup", "permagentd profile-restore"],
                "liveBackupRefused": True, "originalProfileMovedAside": True,
                "byteIdenticalBeforeRestart": [*DATABASES, "config.yaml", "session attachment"],
                "restartedHttpReadback": ["session id", "configuration value", "attachment bytes"],
                "attachmentBytes": len(attachment), "attachmentSha256": hashlib.sha256(attachment).hexdigest(),
                "source": "disposable profile and synthetic upload"}
    finally:
        common["stop_group"](process)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="permagent-recovery-", dir="/private/tmp") as temp:
        receipt = run(args.daemon.resolve(), args.dylibs.resolve(), Path(temp))
    print(json.dumps(receipt, indent=2))
