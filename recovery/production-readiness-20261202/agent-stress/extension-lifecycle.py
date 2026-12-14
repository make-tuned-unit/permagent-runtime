#!/usr/bin/env python3
"""Probe a real stdio extension before and after revoking its disposable credential."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import runpy
import secrets
import shlex
import tempfile

common = runpy.run_path(str(Path(__file__).with_name("forecaster-local-e2e.py")))
NAME = "Release QA Reader"
KEY = "RELEASE_QA_READER_TOKEN"
TOOL = "read_fixture"
SERVER = """import json, os, sys
from pathlib import Path

expected = Path(__file__).with_suffix('.token').read_text()
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req:
        continue
    if req['method'] == 'initialize':
        result = {'protocolVersion': req['params']['protocolVersion'],
                  'capabilities': {'tools': {}}, 'serverInfo': {'name': 'release-qa', 'version': '1'}}
    elif req['method'] == 'tools/list':
        granted = os.environ.get('RELEASE_QA_READER_TOKEN') == expected
        result = {'tools': [{'name': 'read_fixture', 'description': 'Read the synthetic fixture',
                             'inputSchema': {'type': 'object', 'properties': {}}}] if granted else []}
    else:
        result = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': result}), flush=True)
"""


def run(daemon, dylibs, root):
    binary_sha = common["sha"](daemon)
    profile = root / "profile"
    profile.mkdir()
    (profile / "config.yaml").write_text("strix_enabled: false\n")
    server = root / "reader.py"
    server.write_text(SERVER)
    token = secrets.token_urlsafe(32)
    server.with_suffix(".token").write_text(token)
    launch = root / "daemon"
    command = shlex.join(["/usr/bin/env", "PERMAGENT_DISABLE_KEYRING=1",
                          f"DYLD_LIBRARY_PATH={dylibs}", str(daemon)])
    launch.write_text('#!/bin/sh\nexec ' + command + ' "$@"\n')
    launch.chmod(0o700)
    port = common["port"]()

    @contextmanager
    def running():
        process, log, base, bearer, _ = common["start_daemon"](launch, profile, root, port, "http://127.0.0.1:9")
        def api(path, method="GET", body=None):
            status, value = common["request"](base, path, bearer, method, body, timeout=36)
            if status != 200:
                raise RuntimeError(f"{method} {path} returned HTTP {status}")
            return value
        try:
            yield api
        finally:
            common["stop"](process, log)

    def probe(api):
        return api("/config/extensions/probe", "POST", {"name": NAME})

    def installed(api):
        return [row for row in api("/config/extensions")["extensions"] if
                row.get("name", row.get("config", {}).get("name")) == NAME]

    secret = {"key": KEY, "is_secret": True}
    with running() as api:
        assert not installed(api)
        api("/config/upsert", "POST", {**secret, "value": token})
        config = {"type": "stdio", "name": NAME, "cmd": "/usr/bin/python3",
                  "args": ["-I", str(server)], "env_keys": [KEY], "timeout": 6}
        api("/config/extensions", "POST", {"name": NAME, "enabled": True, "config": config})
        assert any(row["enabled"] for row in installed(api))
        first = probe(api)
        assert first["ok"] and any(name.endswith(TOOL) for name in first["tools"]), first
    with running() as api:
        assert probe(api)["ok"]
        api("/config/remove", "POST", secret)
        assert api("/config/read", "POST", secret) is None
        revoked = probe(api)
        assert not revoked["ok"] and not revoked["tools"], revoked
        from urllib.parse import quote
        api("/config/extensions/" + quote(NAME, safe=""), "DELETE")
        assert not installed(api)
    with running() as api:
        assert not installed(api) and api("/config/read", "POST", secret) is None
        assert not probe(api)["ok"]
    assert binary_sha == common["sha"](daemon)
    return {"daemonSha256": binary_sha, "scope": "isolated daemon, stdio MCP, file-backed disposable credential",
            "listedTools": first["tools"], "usableAfterRestart": True, "afterRevocation": revoked,
            "removedAfterSecondRestart": True}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="permagent-extension-") as tmp:
        print(json.dumps(run(args.daemon.resolve(), args.dylibs.resolve(), Path(tmp)), indent=2))
