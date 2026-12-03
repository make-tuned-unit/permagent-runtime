#!/usr/bin/env python3
"""Check a simulated upgrade with old Gmail settings, through the ordinary daemon routes."""
import argparse
import json
from pathlib import Path
import runpy
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
support = runpy.run_path(str(HERE / "split-chat/harness_common.py"))
wait_ready = runpy.run_path(str(HERE / "guard-unpaused-unavailable-worker-fixture.py"))["wait_ready"]


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--launcher", required=True, type=Path)
    args.add_argument("--daemon", required=True, type=Path)
    args.add_argument("--receipt", required=True, type=Path)
    args = args.parse_args()
    with tempfile.TemporaryDirectory(prefix="permagent-legacy-mail-", dir="/private/tmp") as temp:
        root = Path(temp)
        profile = root / "profile"
        secrets = profile / "secrets"
        secrets.mkdir(parents=True, mode=0o700)
        config = profile / "config.yaml"
        config.write_text(json.dumps({
            "concierge_enabled": True, "strix_enabled": False, "fixture_note": "preserve",
            "extensions": {"gmail": {"name": "gmail", "enabled": True, "type": "stdio",
                                      "cmd": "permagent-gmail-mcp", "args": ["legacy"]}},
            "integrations": {"gmail": {"enabled": True}, "fixture": {"enabled": True}},
        }))
        # A presence marker for legacy storage. There is no OAuth credential to revoke.
        (secrets / "gmail_token.json").write_text('{"fixture":true}')
        port = support["free_port"]()
        policy = support["make_sandbox"](root, root, port, port)
        base = f"http://127.0.0.1:{port}"
        env = dict(HOME=str(profile), PERMAGENT_PATH_ROOT=str(profile), PERMAGENT_DISABLE_KEYRING="1",
                   TMPDIR=temp, PATH="/usr/bin:/bin:/usr/sbin:/sbin", LANG="en_US.UTF-8")
        with (root / "daemon.log").open("wb") as log:
            daemon = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", str(policy), args.launcher,
                                       "agent", "--host", "127.0.0.1", "--port", str(port)], env=env,
                                      cwd=temp, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            token = wait_ready(base, daemon, secrets / "daemon_token.json")
            def api(path, method="GET"):
                status, value = support["request"](base, path, token, method)
                if status != 200:
                    raise RuntimeError(f"{method} {path} returned HTTP {status}")
                return value
            before = next(row for row in api("/integrations") if row["provider"] == "gmail")
            assert before == {"provider": "gmail", "connected": False, "token_present": True}, before
            concierge = next(row for row in api("/api/agents/roster")["workers"] if row["id"] == "concierge")
            assert concierge["health_state"] == "disabled", concierge.get("health_state")
            assert api("/integrations/gmail", "DELETE")["token_removed"] is True
            assert api("/integrations/gmail", "DELETE")["token_removed"] is False
            after = next(row for row in api("/integrations") if row["provider"] == "gmail")
            assert after["token_present"] is False and after["connected"] is False
            saved = json.loads(subprocess.check_output(
                ["/usr/bin/ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", config]))
            assert saved["fixture_note"] == "preserve" and saved["integrations"]["fixture"]["enabled"]
            assert not saved["extensions"]["gmail"]["enabled"] and not saved["integrations"]["gmail"]["enabled"]
            assert saved["extensions"]["gmail"]["args"] == ["legacy"]
            receipt = dict(candidateDaemonSha256=support["sha_file"](args.daemon),
                           legacyPreference=True, legacyReaderHealth=concierge["health_state"],
                           before=before, after=after, repeatedCleanupSucceeded=True,
                           unrelatedSettingsPreserved=True, legacyExtensionDisabled=True,
                           scope="synthetic marker; private profile; loopback-only sandbox; no mailbox access")
            args.receipt.write_text(json.dumps(receipt, indent=2) + "\n")
        finally:
            support["stop_group"](daemon)


if __name__ == "__main__":
    main()
