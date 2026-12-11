#!/usr/bin/env python3
"""Manual, loopback-only HTTP protocol smoke for the pinned local Laya server."""

from __future__ import annotations

import argparse
import ipaddress
import json
import math
import os
import signal
import sys
import time
import urllib.parse
import urllib.request
from contextlib import contextmanager
from typing import Any

MAX_RESPONSE_BYTES = 1024 * 1024
DEFAULT_ORIGIN = "http://127.0.0.1:8000"
EXPECTED_MODEL = "english"
CHOICES = ("smoke_a", "smoke_b")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise RuntimeError("redirect refused")


def parse_origin(raw: str) -> tuple[str, int]:
    parsed = urllib.parse.urlsplit(raw)
    if parsed.scheme != "http" or parsed.username is not None or parsed.password is not None:
        raise ValueError("URL must be plain HTTP on a literal loopback IP")
    if parsed.path not in ("", "/") or parsed.query or parsed.fragment:
        raise ValueError("URL must be an origin only, with no path, query, or fragment")
    if not parsed.hostname:
        raise ValueError("URL must contain a literal loopback IP")
    try:
        address = ipaddress.ip_address(parsed.hostname)
    except ValueError as exc:
        raise ValueError("DNS names are refused; use 127.0.0.1 or ::1") from exc
    if not address.is_loopback:
        raise ValueError("URL must use a loopback IP")
    try:
        parsed_port = parsed.port
    except ValueError as exc:
        raise ValueError("URL port is invalid") from exc
    port = 80 if parsed_port is None else parsed_port
    if not 1 <= port <= 65535:
        raise ValueError("URL port must be in 1..=65535")
    host = f"[{address.compressed}]" if address.version == 6 else address.compressed
    return f"http://{host}:{port}", port


def opener() -> urllib.request.OpenerDirector:
    # An empty proxy map prevents urllib from consulting HTTP(S)_PROXY environment variables.
    return urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


@contextmanager
def wall_clock_timeout(seconds: float):
    """Add an absolute deadline around urllib's per-socket-operation timeout."""
    if not hasattr(signal, "setitimer"):
        yield
        return
    old_handler = signal.getsignal(signal.SIGALRM)
    old_timer = signal.getitimer(signal.ITIMER_REAL)

    def expired(_signum, _frame):
        raise TimeoutError("request exceeded its wall-clock deadline")

    signal.signal(signal.SIGALRM, expired)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    started = time.monotonic()
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, old_handler)
        if old_timer[0] > 0:
            remaining = max(0.001, old_timer[0] - (time.monotonic() - started))
            signal.setitimer(signal.ITIMER_REAL, remaining, old_timer[1])


def request_json(
    client: urllib.request.OpenerDirector,
    url: str,
    timeout: float,
    body: dict[str, Any] | None = None,
) -> dict[str, Any]:
    data = None if body is None else json.dumps(body, separators=(",", ":")).encode("utf-8")
    request = urllib.request.Request(
        url,
        data=data,
        method="GET" if body is None else "POST",
        headers={
            "Accept": "application/json",
            **({} if body is None else {"Content-Type": "application/json"}),
            "User-Agent": "permagent-local-laya-smoke/1",
        },
    )
    with wall_clock_timeout(timeout):
        with client.open(request, timeout=timeout) as response:
            if response.status != 200:
                raise RuntimeError(f"HTTP status {response.status}")
            payload = response.read(MAX_RESPONSE_BYTES + 1)
    if len(payload) > MAX_RESPONSE_BYTES:
        raise RuntimeError("response exceeded 1 MiB")
    decoded = json.loads(payload)
    if not isinstance(decoded, dict):
        raise RuntimeError("response JSON must be an object")
    return decoded


def health_view(value: dict[str, Any]) -> dict[str, Any]:
    # An unauthenticated health response may intentionally contain only liveness.
    if value.get("status") != "ok":
        raise RuntimeError("health endpoint did not report status=ok")
    return {
        key: value[key]
        for key in (
            "status",
            "loaded",
            "revisions",
            "device",
            "device_is_preference",
            "checkpoint_devices",
            "cpu_fallbacks",
        )
        if key in value
    }


def finite_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def inspect_response(value: dict[str, Any]) -> dict[str, Any]:
    routing = value.get("routing")
    if not isinstance(routing, dict):
        raise RuntimeError("response is missing routing diagnostics (is strict Jev mode enabled?)")
    actual_model = routing.get("model")
    if actual_model != EXPECTED_MODEL:
        raise RuntimeError(f"routing alias was {actual_model!r}, expected {EXPECTED_MODEL!r}")

    answers = value.get("answers")
    answer = answers.get("candidate_model") if isinstance(answers, dict) else None
    if not isinstance(answer, dict) or answer.get("type") != "choice":
        raise RuntimeError("response is missing the typed choice answer")
    choice = answer.get("choice")
    probabilities = answer.get("probabilities")
    if choice not in CHOICES or not isinstance(probabilities, dict) or set(probabilities) != set(CHOICES):
        raise RuntimeError("choice/probabilities do not match the smoke fixture labels")
    if not all(finite_number(probabilities[label]) and 0 <= probabilities[label] <= 1 for label in CHOICES):
        raise RuntimeError("choice probabilities must be finite values in [0, 1]")

    answer_confidence = answer.get("answer_confidence")
    threshold = answer.get("abstention_threshold")
    if not finite_number(answer_confidence) or not 0 <= answer_confidence <= 1:
        raise RuntimeError("response is missing finite answer_confidence")
    if not finite_number(threshold) or abs(float(threshold)) > 0.0001:
        raise RuntimeError("response did not report the requested zero abstention threshold")
    abstention = answer.get("abstention")
    if abstention not in ("passed", "abstained"):
        raise RuntimeError("response is missing the abstention-gate result")

    usage = value.get("usage")
    if not isinstance(usage, dict):
        raise RuntimeError("response is missing usage diagnostics")
    for key in ("input_tokens", "output_tokens", "state_tokens", "state_tokens_dropped"):
        if not isinstance(usage.get(key), int) or isinstance(usage.get(key), bool) or usage[key] < 0:
            raise RuntimeError(f"usage diagnostic {key!r} must be a nonnegative integer")
    if not isinstance(usage.get("truncated"), bool) or not isinstance(usage.get("truncated_questions"), list):
        raise RuntimeError("response is missing truncation diagnostics")

    return {
        "inference_model": value.get("model"),
        "checkpoint_alias": actual_model,
        "checkpoint_repo": routing.get("repo"),
        "routing_reason": routing.get("reason"),
        "choice": choice,
        "probabilities": probabilities,
        "entropy_confidence": answer.get("confidence"),
        "answer_confidence": answer_confidence,
        "abstention": abstention,
        "abstention_threshold": threshold,
        "low_confidence": answer.get("low_confidence"),
        "usage": usage,
        "diagnostic_notes": [
            "The reported probability/confidence values describe this single smoke request; they do not establish calibration or routing quality.",
            "Checkpoint revision and calibration identity are not verified by this HTTP response.",
        ],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--url",
        default=os.environ.get("PERMAGENT_LAYA_URL", DEFAULT_ORIGIN),
        help="loopback HTTP origin only (default: PERMAGENT_LAYA_URL or %(default)s)",
    )
    parser.add_argument(
        "--timeout-seconds",
        type=float,
        default=120,
        help="bounded decision timeout for cold model load plus one inference (default: 120; max: 120)",
    )
    parser.add_argument("--health-timeout-seconds", type=float, default=5)
    args = parser.parse_args()

    result: dict[str, Any] = {
        "kind": "local_laya_protocol_smoke",
        "protocol_smoke": "failed",
        "routing_quality_evaluated": False,
        "cost_savings_evaluated": False,
        "health_before": None,
        "health_after": None,
    }
    try:
        origin, _ = parse_origin(args.url)
        if not 1 <= args.timeout_seconds <= 120:
            raise ValueError("--timeout-seconds must be in 1..=120")
        if not 1 <= args.health_timeout_seconds <= 10:
            raise ValueError("--health-timeout-seconds must be in 1..=10")
        client = opener()
        result["origin"] = origin
        result["checkpoint_requested"] = EXPECTED_MODEL
        result["decision_timeout_seconds"] = args.timeout_seconds
        result["health_before"] = health_view(
            request_json(client, f"{origin}/health", args.health_timeout_seconds)
        )

        body = {
            "state": (
                "Manual protocol smoke fixture. Two arbitrary labels are provided solely to exercise "
                "the typed-choice endpoint; no production routing decision is being made."
            ),
            "questions": {
                "candidate_model": {
                    "type": "choice",
                    "instructions": "Choose either fixture label to exercise the typed-choice protocol.",
                    "criteria": {
                        "smoke_a": "Protocol fixture alpha; no production capability claim.",
                        "smoke_b": "Protocol fixture beta; no production capability claim.",
                    },
                }
            },
            "model": EXPECTED_MODEL,
            "max_len": 512,
            "head_max_len": 192,
            "min_confidence": 0.0,
        }
        started = time.monotonic()
        try:
            response = request_json(
                client, f"{origin}/v1/systemone", args.timeout_seconds, body
            )
            result["elapsed_seconds"] = round(time.monotonic() - started, 3)
            result["protocol_diagnostics"] = inspect_response(response)
            result["protocol_smoke"] = "passed"
            result["inference_observed"] = True
        finally:
            try:
                result["health_after"] = health_view(
                    request_json(client, f"{origin}/health", args.health_timeout_seconds)
                )
            except Exception as exc:  # health-after failure is still visible in JSON
                result["health_after_error"] = type(exc).__name__
        result["note"] = "Protocol/inference smoke only; evaluate held-out outcomes separately before making routing claims."
        exit_code = 0
    except Exception as exc:
        result["error_type"] = type(exc).__name__
        result["error"] = str(exc)
        exit_code = 1

    print(json.dumps(result, indent=2, sort_keys=True, allow_nan=False))
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
