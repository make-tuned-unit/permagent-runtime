#!/usr/bin/env python3
"""Exercise custom-provider billing through the normal local daemon API.

No provider file is edited directly and no model request is sent. A disposable
profile is configured through POST/GET/PUT/DELETE endpoints; the daemon is
sandboxed to loopback so this checks the product persistence path only.
"""
from __future__ import annotations

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.parse
import uuid
import urllib.request

from harness_common import free_port, make_sandbox, request, sha_file, stop_group

ROOT = Path(__file__).resolve().parents[4]
UI_BROWSER_RUNNER = Path(__file__).with_name("provider_billing_browser.mjs")


def require(ok: bool, message: str) -> None:
    if not ok:
        raise RuntimeError(message)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, default=Path("/private/tmp/permagent-20261202-run-candidate"))
    parser.add_argument("--daemon", type=Path, required=True,
                        help="the exact daemon binary being exercised (used for the receipt digest)")
    parser.add_argument("--receipt", type=Path, default=Path(__file__).with_name("provider-billing-api.json"))
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--browser-ui", action="store_true",
                        help="also create a provider by clicking the actual Settings form in Chromium")
    args = parser.parse_args()
    launcher = args.launcher.resolve(strict=True)
    daemon_binary = args.daemon.resolve(strict=True)

    run_root = Path(tempfile.mkdtemp(prefix="permagent-provider-billing-", dir="/private/tmp"))
    profile = run_root / "profile"
    profile.mkdir(mode=0o700)
    profile.chmod(0o700)
    port = free_port()
    ui_port = free_port() if args.browser_ui else port
    provider_port = free_port() if args.browser_ui else port
    while provider_port in {port, ui_port}:
        provider_port = free_port()
    policy = make_sandbox(run_root, run_root, port, provider_port)
    base = f"http://127.0.0.1:{port}"
    log_path = run_root / "daemon.log"
    daemon = None
    vite = None
    model_server = None
    model_server_thread = None
    created: list[str] = []
    model_listing_requests: list[str] = []
    model_inference_requests: list[str] = []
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
        if args.browser_ui:
            # The ordinary browser shell starts at first-run setup in a fresh
            # profile. Mark only this disposable profile complete through its
            # normal config API so the UI test can enter Settings without
            # choosing a provider or sending any inference.
            status, _ = request(
                base, "/config/upsert", token, "POST",
                {"key": "wizard_complete", "value": True, "is_secret": False},
            )
            require(status == 200, f"could not complete disposable onboarding via API: HTTP {status}")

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
        browser_result = None
        if args.browser_ui:
            class ModelListFixture(BaseHTTPRequestHandler):
                def do_GET(self):
                    model_listing_requests.append(self.path)
                    if not self.path.rstrip("/").endswith("/models"):
                        self.send_error(404)
                        return
                    body = json.dumps({
                        "object": "list",
                        "data": [{"id": "billing_fixture", "object": "model", "owned_by": "fixture"}],
                    }).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

                def do_POST(self):
                    model_inference_requests.append(self.path)
                    self.send_error(400, "this no-inference fixture accepts only model listing")

                def log_message(self, _format, *_args):
                    return

            model_server = ThreadingHTTPServer(("127.0.0.1", provider_port), ModelListFixture)
            model_server_thread = threading.Thread(target=model_server.serve_forever, daemon=True)
            model_server_thread.start()

            ui_dir = ROOT / "ui/command-center"
            vite_env = dict(safe_env)
            vite_env.update({
                "HOME": str(profile), "TMPDIR": str(run_root),
                "VITE_DAEMON_URL": base,
                "PERMAGENT_UI_CACHE_DIR": str(run_root / "vite-cache"),
                "GOOSE_TELEMETRY_ENABLED": "false",
            })
            vite_log = run_root / "vite.log"
            with vite_log.open("wb") as output:
                vite = subprocess.Popen(
                    ["pnpm", "exec", "vite", "--host", "127.0.0.1", "--port", str(ui_port), "--strictPort"],
                    cwd=ui_dir, env=vite_env, stdout=output, stderr=subprocess.STDOUT,
                    start_new_session=True,
                )
            app_url = f"http://127.0.0.1:{ui_port}/ui/"
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                if vite.poll() is not None:
                    raise RuntimeError(f"Vite UI fixture exited early ({vite.returncode})")
                try:
                    with urllib.request.urlopen(app_url, timeout=2) as response:
                        if response.status == 200:
                            break
                except Exception:
                    time.sleep(0.25)
            else:
                raise RuntimeError("isolated Vite UI did not become ready")

            browser_env = dict(vite_env)
            browser_env["PATH"] = safe_env.get("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            browser = subprocess.run(
                ["node", str(UI_BROWSER_RUNNER)],
                cwd=ROOT, env=browser_env,
                input=json.dumps({
                    "appUrl": app_url,
                    "token": token,
                    "displayName": f"Browser Billing Fixture {uuid.uuid4().hex[:8]}",
                    "apiUrl": f"http://127.0.0.1:{provider_port}/v1",
                    "debugScreenshot": str(run_root / "browser-ui-debug.png"),
                }),
                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                timeout=120, check=False,
            )
            if browser.returncode != 0:
                raise RuntimeError("browser form acceptance failed: " + browser.stderr[-1800:])
            browser_result = json.loads(browser.stdout.strip().splitlines()[-1])
            browser_provider_id = browser_result["providerId"]
            created.append(browser_provider_id)
            browser_path = f"/config/custom-providers/{urllib.parse.quote(browser_provider_id)}"
            status, browser_saved = request(base, browser_path, token)
            require(status == 200 and browser_saved["config"]["cost_tier"] == "local_free",
                    "browser-created tier was not persisted in normal API readback")
            status, _ = request(base, browser_path, token, "DELETE")
            require(status == 200, f"browser provider cleanup failed with HTTP {status}")
            created.remove(browser_provider_id)
            require(bool(model_listing_requests) and not model_inference_requests,
                    "browser create/test must make a metadata listing only and no model request")

        receipt = {
            "schema": "permagent-custom-provider-billing-api-v1",
            "result": "passed",
            "candidateDaemonSha256": sha_file(daemon_binary),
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
            "disposableSetup": "wizard_complete set through /config/upsert so browser starts in Settings; no model selected or prompted",
            "browserForm": browser_result,
            "browserEndpointChecks": {
                "modelListingPaths": model_listing_requests,
                "modelInferenceRequests": model_inference_requests,
                "metadataOnly": not model_inference_requests,
            } if args.browser_ui else None,
        }
        args.receipt.parent.mkdir(parents=True, exist_ok=True)
        args.receipt.write_text(json.dumps(receipt, sort_keys=True, indent=2) + "\n")
        print(json.dumps({"result": "passed", "receipt": str(args.receipt), "providerCount": 2}, sort_keys=True))
        return 0
    finally:
        if daemon is not None:
            stop_group(daemon)
        if vite is not None:
            stop_group(vite)
        if model_server is not None:
            model_server.shutdown()
            model_server.server_close()
        if model_server_thread is not None:
            model_server_thread.join(timeout=3)
        # On assertion failure, teardown removes the entire disposable profile
        # including any provider created before the failed check.
        if not args.keep_scratch:
            shutil.rmtree(run_root, ignore_errors=True)
        else:
            print(f"scratch retained at {run_root}")


if __name__ == "__main__":
    raise SystemExit(main())
