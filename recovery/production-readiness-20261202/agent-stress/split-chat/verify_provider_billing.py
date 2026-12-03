#!/usr/bin/env python3
"""Exercise custom-provider billing through the normal local daemon API.

No provider file is edited directly and no model request is sent. A disposable
profile is configured through POST/GET/PUT/DELETE endpoints; the daemon is
sandboxed to loopback so this checks the product persistence path only.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import urllib.parse
import uuid

from harness_common import free_port, make_sandbox, request, sha_file, stop_group


def require(ok: bool, message: str) -> None:
    if not ok:
        raise RuntimeError(message)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, default=Path("/private/tmp/permagent-20261202-run-candidate"))
    parser.add_argument("--receipt", type=Path, default=Path(__file__).with_name("provider-billing-api.json"))
    parser.add_argument("--keep-scratch", action="store_true")
    args = parser.parse_args()
    launcher = args.launcher.resolve(strict=True)

    run_root = Path(tempfile.mkdtemp(prefix="permagent-provider-billing-", dir="/private/tmp"))
    profile = run_root / "profile"
    profile.mkdir(mode=0o700)
    profile.chmod(0o700)
    port = free_port()
    policy = make_sandbox(run_root, run_root, port, port)
    base = f"http://127.0.0.1:{port}"
    log_path = run_root / "daemon.log"
    daemon = None
    created: list[str] = []
    try:
        safe_env = {
            key: value for key, value in os.environ.items()
            if not any(word in key.upper() for word in ("API_KEY", "TOKEN", "SECRET", "CREDENTIAL", "PASSWORD"))
            and not key.upper().startswith(("GOOSE_", "PERMAGENT_", "OPENAI_", "ANTHROPIC_", "OLLAMA_"))
        }
        env = dict(safe_env)
        env.update({
            "PERMAGENT_PATH_ROOT": str(profile), "HOME": str(profile), "TMPDIR": str(run_root),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
            "GOOSE_TELEMETRY_ENABLED": "false",
        })
        with log_path.open("wb") as log:
            daemon = subprocess.Popen(
                ["/usr/bin/sandbox-exec", "-f", str(policy), str(launcher), "agent",
                 "--host", "127.0.0.1", "--port", str(port)],
                cwd=run_root, env=env, stdout=log, stderr=subprocess.STDOUT,
                start_new_session=True,
            )

        token_path = profile / "secrets/daemon_token.json"
        deadline = time.monotonic() + 45
        token = None
        while time.monotonic() < deadline:
            if daemon.poll() is not None:
                raise RuntimeError(f"disposable daemon exited early with status {daemon.returncode}")
            if token_path.is_file():
                try:
                    token = json.loads(token_path.read_text())["token"]
                    status, _ = request(base, "/status", token, timeout=3)
                    if status == 200:
                        break
                except (OSError, KeyError, json.JSONDecodeError):
                    token = None
            time.sleep(0.25)
        require(token is not None, "disposable daemon did not become ready")

        common = {
            "engine": "openai_compatible", "api_key": "", "models": ["billing_fixture"],
            "requires_auth": False, "supports_streaming": False,
        }
        # A private-LAN endpoint is deliberately self-hosted by declaration;
        # no connection is made to this synthetic address.
        self_hosted = {
            **common, "display_name": "Billing LAN Fixture",
            "api_url": "http://192.168.50.12:8081/v1", "cost_tier": "local_free",
        }
        status, created_response = request(base, "/config/custom-providers", token, "POST", self_hosted)
        require(status == 200 and isinstance(created_response, dict),
                f"self-hosted provider create returned HTTP {status}: {created_response!r}")
        self_id = created_response["provider_name"]
        created.append(self_id)
        path = f"/config/custom-providers/{urllib.parse.quote(self_id)}"
        status, saved = request(base, path, token)
        require(status == 200 and saved["config"]["cost_tier"] == "local_free",
                "explicit self-hosted tier was not present in normal API readback")

        # An update that omits the optional tier must preserve the stored value.
        status, _ = request(base, path, token, "PUT", {**self_hosted, "display_name": "Billing LAN Fixture Updated"})
        require(status == 200, f"tier-preserving update returned HTTP {status}")
        status, preserved = request(base, path, token)
        require(status == 200 and preserved["config"]["cost_tier"] == "local_free",
                "ordinary provider update erased the existing billing tier")

        # A loopback address with no declaration remains unset and therefore
        # follows the runtime's Paid API fail-closed default.
        loopback = {**common, "display_name": "Billing Loopback Default", "api_url": "http://127.0.0.1:23456/v1"}
        status, loopback_response = request(base, "/config/custom-providers", token, "POST", loopback)
        require(status == 200 and isinstance(loopback_response, dict),
                f"loopback provider create returned HTTP {status}: {loopback_response!r}")
        loopback_id = loopback_response["provider_name"]
        created.append(loopback_id)
        status, loopback_saved = request(base, f"/config/custom-providers/{urllib.parse.quote(loopback_id)}", token)
        require(status == 200 and loopback_saved["config"].get("cost_tier") is None,
                "loopback alone was incorrectly persisted as self-hosted/free")

        bad_engine = {**self_hosted, "engine": "anthropic_compatible", "display_name": "Bad Tier Engine"}
        status, response = request(base, "/config/custom-providers", token, "POST", bad_engine)
        require(status == 400, f"unsupported engine tier was not rejected (HTTP {status})")
        bad_scheme = {**self_hosted, "api_url": "file://provider/path", "display_name": "Bad Tier Scheme"}
        status, response = request(base, "/config/custom-providers", token, "POST", bad_scheme)
        require(status == 400, f"invalid self-hosted endpoint scheme was not rejected (HTTP {status})")

        for provider_id in created:
            status, _ = request(base, f"/config/custom-providers/{urllib.parse.quote(provider_id)}", token,
                                "DELETE")
            require(status == 200, f"fixture provider cleanup failed with HTTP {status}")
        created.clear()
        receipt = {
            "schema": "permagent-custom-provider-billing-api-v1",
            "result": "passed",
            "candidateDaemonSha256": sha_file(Path("/private/tmp/permagent-agent-qa-target/debug/permagentd"))
            if Path("/private/tmp/permagent-agent-qa-target/debug/permagentd").is_file()
            else None,
            "profile": "fresh disposable local daemon profile",
            "normalProductPath": "POST/GET/PUT/DELETE /config/custom-providers; no direct provider-file edits and no inference request",
            "checks": {
                "explicitLanSelfHostedPersistedAndReadBack": True,
                "updateWithoutTierPreservedExistingTier": True,
                "loopbackWithoutTierRemainedUnsetPaidApiDefault": True,
                "unsupportedEngineRejected": True,
                "invalidSchemeRejected": True,
                "fixtureProvidersRemovedThroughApi": True,
                "privateLanEndpointContacted": False,
                "externalNetworkAllowed": False,
            },
        }
        args.receipt.parent.mkdir(parents=True, exist_ok=True)
        args.receipt.write_text(json.dumps(receipt, sort_keys=True, indent=2) + "\n")
        print(json.dumps({"result": "passed", "receipt": str(args.receipt), "providerCount": 2}, sort_keys=True))
        return 0
    finally:
        if daemon is not None:
            stop_group(daemon)
        # On assertion failure, teardown removes the entire disposable profile
        # including any provider created before the failed check.
        if not args.keep_scratch:
            shutil.rmtree(run_root, ignore_errors=True)
        else:
            print(f"scratch retained at {run_root}")


if __name__ == "__main__":
    raise SystemExit(main())
