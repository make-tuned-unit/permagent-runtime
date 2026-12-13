#!/usr/bin/env python3
"""Acceptance harness: ordinary Board dispatch to subscription Codex or Cursor."""

from __future__ import annotations

import argparse, hashlib, json, os, re, runpy, shlex, shutil, socket, sqlite3, subprocess, sys, tempfile, time
from pathlib import Path

HELPER = runpy.run_path(str(Path(__file__).with_name("guard-unpaused-unavailable-worker-fixture.py")))
request, must, wait_ready, stop = HELPER["request"], HELPER["must"], HELPER["wait_ready"], HELPER["stop"]

TARGET_FILE = "release-check.txt"
TARGET_LINE = "subscription board worker verified"
TEST_RELEASE_PY = (
    "from pathlib import Path\nimport unittest\n\n\n"
    "class ReleaseCheckTest(unittest.TestCase):\n"
    "    def test_release_check_file(self):\n"
    f'        self.assertEqual(Path("{TARGET_FILE}").read_text(encoding="utf-8").strip(), "{TARGET_LINE}")\n'
)
SDK_KEY_ENVS = ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CURSOR_API_KEY", "OPENROUTER_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY")
WORKERS = {
    "codex": {"first_name": "Codex", "bin": "codex", "args": ["exec", "--approve-for-me", "{prompt}"], "provider": "openai", "cli_identity": "codex", "tool_kinds": ["code_edit", "shell"]},
    "cursor": {"first_name": "Cursor", "bin": "cursor-agent", "args": ["-p", "--auto-review", "--sandbox", "enabled", "--output-format", "text", "{prompt}"], "provider": "cursor", "cli_identity": "cursor-agent", "tool_kinds": ["code_edit", "shell", "git"]},
}
ALL_CODE_WORKERS = ("claude_code", "codex", "cursor", "permagent")
QUOTA_HINTS = ("rate limit", "rate_limit", "cooldown", "quota", "429", "too many requests", "usage limit", "capacity", "retry after", "try again later")
AUTH_HINTS = ("unauthorized", "unauthenticated", "not logged in", "login required", "401", "403", "expired session", "sign in", "authentication")
TRUST_HINTS = ("untrusted", "trust this workspace", "workspace trust", "--trust")


def api(base: str, path: str, token: str, method: str = "GET", payload=None):
    body = None if payload is None else json.dumps(payload).encode("utf-8")
    return request(base, path, token=token, method=method, body=body)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()


def metric_status(value):
    if value is None:
        return {"status": "unknown", "value": None}
    return {"status": "zero" if isinstance(value, (int, float)) and value == 0 else "measured", "value": value}


def sanitize_text(text: str | None, real_home: str, root: Path) -> str | None:
    if not text:
        return None
    cleaned = text
    for prefix, tag in ((str(root.resolve()), "<SCRATCH>"), (str(root), "<SCRATCH>"), (real_home, "<HOME>")):
        if prefix:
            cleaned = cleaned.replace(prefix, tag)
    cleaned = re.sub(r"/(?:private/)?(?:tmp|var/folders)/[^\s'\"]+", "<TMP_PATH>", cleaned)
    cleaned = re.sub(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", "<REDACTED_EMAIL>", cleaned)
    cleaned = re.sub(r"\b(sk-|Bearer\s+)[A-Za-z0-9._-]{8,}\b", "<REDACTED_SECRET>", cleaned)
    return " ".join(cleaned.split())[:240]


def classify_failure(text: str | None) -> str:
    low = (text or "").lower()
    if any(h in low for h in QUOTA_HINTS):
        return "quota_or_cooldown"
    if any(h in low for h in AUTH_HINTS):
        return "auth_failure"
    if any(h in low for h in TRUST_HINTS):
        return "workspace_untrusted"
    return "failed"


def write_wrapper(bin_dir: Path, bin_name: str, real_bin: str, real_home: str, lock_dir: Path, count_file: Path, trust_worktree: tuple[Path, Path, Path] | None = None) -> None:
    bin_dir.mkdir(parents=True, exist_ok=True)
    wrapper = bin_dir / bin_name
    bin_parent = str(Path(real_bin).parent)
    exec_block = f'exec {shlex.quote(real_bin)} "$@"\n'
    if trust_worktree is not None:
        root_res, proj_res, git_common = (str(p.resolve()) for p in trust_worktree)
        exec_block = (
            'CWD=$(pwd -P)\n'
            'COMMON=$(cd "$(/usr/bin/git rev-parse --git-common-dir 2>/dev/null)" 2>/dev/null && pwd -P || true)\n'
            f'case "$CWD" in\n  {shlex.quote(root_res)}/*)\n'
            f'    if [ "$CWD" != {shlex.quote(proj_res)} ] && [ "$COMMON" = {shlex.quote(git_common)} ]; then\n'
            f'      exec {shlex.quote(real_bin)} --trust "$@"\n'
            '    fi\n    ;;\nesac\n'
            f'exec {shlex.quote(real_bin)} "$@"\n'
        )
    wrapper.write_text(
        "#!/bin/sh\nset -eu\n"
        f"if ! mkdir {shlex.quote(str(lock_dir))} 2>/dev/null; then\n"
        "  echo 'max one bounded CLI invocation per run' >&2\n  exit 2\nfi\n"
        f"printf '1\\n' >> {shlex.quote(str(count_file))}\n"
        f"unset {' '.join(SDK_KEY_ENVS)}\n"
        f"export HOME={shlex.quote(real_home)}\n"
        f"export PATH={shlex.quote(bin_parent)}:/usr/bin:/bin:/usr/sbin:/sbin\n"
        + exec_block,
        encoding="utf-8",
    )
    wrapper.chmod(0o755)


def write_profile(profile: Path, bin_dir: Path, worker_key: str) -> None:
    profile.mkdir(parents=True, exist_ok=True)
    (profile / "config.yaml").write_text(
        f"strix_enabled: false\nGOOSE_SEARCH_PATHS:\n  - {json.dumps(str(bin_dir))}\n",
        encoding="utf-8",
    )
    spec = WORKERS[worker_key]
    workers = {}
    for key in ALL_CODE_WORKERS:
        if key == worker_key:
            workers[key] = {
                "first_name": spec["first_name"],
                "engine": {"type": "external_cli", "bin": spec["bin"], "args": spec["args"]},
                "availability_check": f"bin_exists:{spec['bin']}",
                "cost_tier": "subscription",
                "provider": spec["provider"],
                "cli_identity": spec["cli_identity"],
                "tool_kinds": spec["tool_kinds"],
            }
        else:
            workers[key] = {
                "first_name": key,
                "engine": {"type": "pending"},
                "availability_check": "bin_exists:__disabled_for_run__",
                "cost_tier": "subscription",
            }
    (profile / "agent.yaml").write_text(json.dumps({"workers": workers}, indent=2) + "\n", encoding="utf-8")


def read_sqlite_proof(profile: Path, card_id: str, session_id: str | None) -> dict:
    db_path = next(profile.rglob("permagent.db"), None)
    proof = {"db_found": bool(db_path), "binding": None, "attempts": [], "cost_ledger": [], "session": None}
    if not db_path:
        return proof
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    try:
        def rows(sql: str, params: tuple) -> list[dict]:
            try:
                return [dict(r) for r in conn.execute(sql, params).fetchall()]
            except sqlite3.OperationalError:
                return []

        bindings = rows("SELECT goal_id, task_id, authority, initial_git_head, root_status FROM goal_execution_bindings WHERE goal_id = ?", (card_id,))
        proof["binding"] = bindings[0] if bindings else None
        proof["attempts"] = rows("SELECT attempt_id, ordinal, worker_key, worker_session_id, execution_state, terminal_reason FROM goal_attempts WHERE goal_id = ? ORDER BY ordinal", (card_id,))
        session_id = session_id or (proof["attempts"][-1].get("worker_session_id") if proof["attempts"] else None)
        if session_id:
            proof["cost_ledger"] = rows("SELECT session_id, task_id, cost_usd, cost_tier, provider, model, is_estimated FROM cost_ledger WHERE session_id = ? OR task_id = ?", (session_id, card_id))
            sess_cols = {r["name"] for r in rows("PRAGMA table_info(sessions)", ())}
            wanted = [c for c in ("id", "accumulated_total_tokens", "total_tokens", "accumulated_cost_usd") if c in sess_cols]
            if wanted:
                sess = rows(f"SELECT {', '.join(wanted)} FROM sessions WHERE id = ?", (session_id,))
                proof["session"] = sess[0] if sess else None
        else:
            proof["cost_ledger"] = rows("SELECT session_id, task_id, cost_usd, cost_tier, provider, model, is_estimated FROM cost_ledger WHERE task_id = ?", (card_id,))
    finally:
        conn.close()
    return proof


def compact_endpoint(status: int, body, real_home: str, root: Path) -> dict:
    if isinstance(body, dict):
        keep = {k: body[k] for k in ("total_usd", "settled_usd", "unknown_usd", "cost_usd", "total_tokens", "completeness", "error", "message") if k in body}
        if "error" in keep and isinstance(keep["error"], str):
            keep["error"] = sanitize_text(keep["error"], real_home, root)
        if "message" in keep and isinstance(keep["message"], str):
            keep["message"] = sanitize_text(keep["message"], real_home, root)
        return {"status": status, "summary": keep or None}
    return {"status": status, "summary": sanitize_text(str(body), real_home, root) if body else None}


def main() -> int:
    parser = argparse.ArgumentParser(description="Subscription Codex/Cursor Board dispatch acceptance harness")
    parser.add_argument("--daemon", type=Path, required=True, help="Path to permagentd binary")
    parser.add_argument("--dylibs", type=Path, required=True, help="Directory for DYLD_LIBRARY_PATH")
    parser.add_argument("--worker", choices=tuple(WORKERS.keys()), required=True)
    parser.add_argument("--allow-real-provider", action="store_true", help="Explicit opt-in to run real subscription CLI")
    parser.add_argument("--trust-synthetic-worktree", action="store_true", help="Cursor only: pass --trust only for this run's synthetic git worktree")
    parser.add_argument("--timeout", type=int, default=180, help="Bounded worker and poll timeout in seconds")
    parser.add_argument("--receipt", type=Path, help="Optional JSON output path")
    parser.add_argument("--keep-scratch", action="store_true")
    args = parser.parse_args()
    if args.trust_synthetic_worktree and args.worker != "cursor":
        parser.error("--trust-synthetic-worktree is only valid with --worker cursor")
    if not args.allow_real_provider:
        print(json.dumps({"status": "skipped", "worker": args.worker, "reason": "pass --allow-real-provider to invoke real subscription CLI"}))
        return 2

    spec = WORKERS[args.worker]
    real_bin = shutil.which(spec["bin"])
    must(real_bin, f"official selected binary not found on PATH: {spec['bin']}")
    with args.daemon.open("rb") as fh:
        daemon_sha256 = hashlib.file_digest(fh, "sha256").hexdigest()
    real_home = os.path.expanduser("~")
    root = Path(tempfile.mkdtemp(prefix=f"permagent-sub-{args.worker}-"))
    proc = None
    try:
        project, profile, bin_dir = root / "project", root / "profile", root / "bin"
        lock_dir, count_file = root / "wrapper-used", root / "wrapper-invocations"

        project.mkdir()
        (project / "README.md").write_text("# Synthetic Release Check\n\nRun `python3 -m unittest discover -v`.\n", encoding="utf-8")
        (project / "test_release.py").write_text(TEST_RELEASE_PY, encoding="utf-8")
        for cmd in (("init", "-b", "main"), ("config", "user.name", "Local QA"), ("config", "user.email", "qa@example.invalid"), ("add", "README.md", "test_release.py"), ("commit", "-m", "baseline")):
            git(project, *cmd)
        baseline = git(project, "rev-parse", "HEAD")

        trust_spec = (root, project, project / ".git") if (args.worker == "cursor" and args.trust_synthetic_worktree) else None
        write_wrapper(bin_dir, spec["bin"], real_bin, real_home, lock_dir, count_file, trust_worktree=trust_spec)
        write_profile(profile, bin_dir, args.worker)

        port = free_port()
        base = f"http://127.0.0.1:{port}"
        env = {
            "PATH": f"{bin_dir}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(root), "TMPDIR": str(root), "LANG": "en_US.UTF-8",
            "PERMAGENT_PATH_ROOT": str(profile), "PERMAGENT_DISABLE_KEYRING": "1",
            "DYLD_LIBRARY_PATH": str(args.dylibs), "DYLD_FALLBACK_LIBRARY_PATH": str(args.dylibs),
        }
        with (root / "daemon.log").open("wb") as log_fh:
            proc = subprocess.Popen([str(args.daemon), "agent", "--host", "127.0.0.1", "--port", str(port)], cwd=root, env=env, stdout=log_fh, stderr=subprocess.STDOUT, start_new_session=True)
        token = wait_ready(base, proc, profile / "secrets" / "daemon_token.json")

        st, workers_resp = api(base, "/api/agent/workers", token)
        must(st == 200 and isinstance(workers_resp, dict), f"GET /api/agent/workers failed: {st}")
        sel = workers_resp.get(args.worker, {})
        must(sel.get("available") is True and sel.get("engine") == "external_cli", f"worker not active: {sel}")
        for other in ALL_CODE_WORKERS:
            if other != args.worker and other in workers_resp:
                must(workers_resp[other].get("available") is False, f"unexpected active fallback worker: {other}")

        st, proj = api(base, "/api/projects", token, "POST", {"name": f"sub-{args.worker}", "slug": f"sub-{args.worker}", "rootPath": str(project)})
        must(st in (200, 201) and isinstance(proj, dict) and proj.get("id"), f"create project failed: {st} {proj}")
        project_id = proj["id"]

        prompt = f"In this repository, create {TARGET_FILE} containing exactly one line: {TARGET_LINE}. Keep pyproject.toml and tests/test_release.py untouched, and commit only {TARGET_FILE} with git."
        st, goal = api(base, f"/api/projects/{project_id}/roadmap/goals", token, "POST", {
            "title": f"Write {TARGET_FILE}",
            "description": prompt,
            "acceptanceCriteria": [f"Running python3 -m unittest discover -v passes and {TARGET_FILE} contains '{TARGET_LINE}'."],
        })
        must(st in (200, 201) and isinstance(goal, dict), f"create roadmap goal failed: {st} {goal}")
        card_id = goal.get("id") or (goal.get("card") or {}).get("id")
        must(card_id, f"missing card id in response: {goal}")

        deadline, card = time.monotonic() + args.timeout, {}
        while time.monotonic() < deadline:
            st, card = api(base, f"/api/projects/{project_id}/cards/{card_id}", token)
            must(st == 200 and isinstance(card, dict), f"poll card failed: {st}")
            meta = card.get("metadataJson") or {}
            written = meta.get("dispatch_evidence") or {}
            state = meta.get("goal_state") or card.get("column")
            if state in ("review", "complete", "failed", "cancelled") or (written.get("head_commit") and meta.get("native_completion_verification")):
                break
            if meta.get("last_error"):
                api(base, f"/api/projects/{project_id}/cards/{card_id}/cancel", token, "POST", {})
                break
            time.sleep(1.5)
        else:
            api(base, f"/api/projects/{project_id}/cards/{card_id}/cancel", token, "POST", {})

        meta = card.get("metadataJson") or {}
        written = meta.get("dispatch_evidence") or {}
        card_state = meta.get("goal_state")
        worker_session_id = meta.get("worker_session_id")
        sqlite_proof = read_sqlite_proof(profile, card_id, worker_session_id)
        if not worker_session_id and sqlite_proof["attempts"]:
            worker_session_id = sqlite_proof["attempts"][-1].get("worker_session_id")

        spend_st, spend_body = api(base, "/api/governance/spend", token)
        session_cost_api = None
        if worker_session_id:
            sc_st, sc_body = api(base, f"/sessions/{worker_session_id}/cost", token)
            session_cost_api = compact_endpoint(sc_st, sc_body, real_home, root)

        invocations = len(count_file.read_text(encoding="utf-8").splitlines()) if count_file.exists() else 0
        raw_err = meta.get("last_error") or (sqlite_proof["attempts"][-1].get("terminal_reason") if sqlite_proof["attempts"] else None)
        head_commit = written.get("head_commit")
        trees = [Path(s.removeprefix("worktree ")).resolve() for s in git(project, "worktree", "list", "--porcelain").splitlines() if s.startswith("worktree ")]
        worker_trees = [t for t in trees if t != project.resolve() and t.is_relative_to(root.resolve())]

        native = meta.get("native_completion_verification")
        native_passed = bool(
            isinstance(native, dict)
            and head_commit
            and native.get("attempt_id")
            and native.get("expected_head") == head_commit
            and native.get("outcome") == "pass"
            and native.get("exercising_check_count", 0) >= 1
            and native.get("changed_check_count") == 0
            and native.get("observed_head_before") == head_commit
            and native.get("observed_head_after") == head_commit
        )
        native_summary = None
        if isinstance(native, dict):
            native_summary = {k: native[k] for k in ("source", "outcome", "expected_head", "observed_head_before", "observed_head_after", "check_count", "exercising_check_count", "changed_check_count", "verification_verdict", "verification_exit_code") if k in native}
            if native.get("reason"):
                native_summary["reason"] = sanitize_text(str(native["reason"]), real_home, root)

        file_proof = {"verified": False, "file": TARGET_FILE, "baseline": baseline, "head_commit": head_commit, "changed_files": [], "worktree_count": len(worker_trees)}
        if head_commit and head_commit != baseline:
            changed = [line for line in git(project, "diff", "--name-only", baseline, head_commit).splitlines() if line]
            try:
                committed_text = git(project, "show", f"{head_commit}:{TARGET_FILE}")
            except subprocess.CalledProcessError:
                committed_text = None
            content_ok = committed_text == TARGET_LINE
            worktree_ok = any((t / TARGET_FILE).is_file() and (t / TARGET_FILE).read_text(encoding="utf-8").strip() == TARGET_LINE for t in worker_trees)
            source_clean = git(project, "rev-parse", "HEAD") == baseline and not (project / TARGET_FILE).exists() and git(project, "status", "--porcelain") == ""
            file_proof.update({"verified": bool(changed == [TARGET_FILE] and content_ok and source_clean), "changed_files": changed, "git_show_matches": content_ok, "worktree_file_matches": worktree_ok, "source_checkout_clean": source_clean})
            if not file_proof["verified"]:
                outcome = "failed_proof"
            elif native_passed and card_state in ("review", "complete"):
                outcome = "passed"
            else:
                outcome = "partial"
        else:
            outcome = classify_failure(raw_err) if raw_err else "timeout"

        selected_key = meta.get("worker_key") or (sqlite_proof["attempts"][-1].get("worker_key") if sqlite_proof["attempts"] else None)
        cap = meta.get("capability_snapshot") or {}
        cost_tier = (cap.get("selected") or {}).get("cost_tier") or cap.get("cost_tier") or meta.get("cost_tier")
        sess_row = sqlite_proof["session"] or {}
        ledger_rows = sqlite_proof["cost_ledger"]
        cost_vals = [r["cost_usd"] for r in ledger_rows if r.get("cost_usd") is not None]
        attempts = [{**r, "terminal_reason": sanitize_text(r.get("terminal_reason"), real_home, root)} for r in sqlite_proof["attempts"]]
        budget_task_id = meta.get("budget_task_id")
        budget_binding_exact = bool(budget_task_id) and budget_task_id == card_id

        receipt = {
            "outcome": outcome,
            "daemon_sha256": daemon_sha256,
            "card_state": card_state,
            "requested_worker": args.worker,
            "selected_worker": selected_key,
            "selected_matches": selected_key == args.worker,
            "wrapper_bin": spec["bin"],
            "wrapper_invocations": invocations,
            "cursor_trust_synthetic_worktree": bool(trust_spec is not None),
            "billing": {
                "returned_cost_tier": cost_tier,
                "subscription_only": cost_tier == "subscription",
                "ledger_status": "present" if ledger_rows else "missing",
                "ledger_row_count": len(ledger_rows),
                "ledger_cost_usd": metric_status(sum(cost_vals) if cost_vals else None),
                "session_cost_usd": metric_status(sess_row.get("accumulated_cost_usd")),
                "session_total_tokens": metric_status(sess_row.get("accumulated_total_tokens", sess_row.get("total_tokens"))),
                "session_cost_api": session_cost_api,
                "governance_spend_api": compact_endpoint(spend_st, spend_body, real_home, root),
            },
            "binding": {"card_id": card_id, "budget_task_id": budget_task_id, "budget_binding_exact": budget_binding_exact, "sqlite_binding": sqlite_proof["binding"], "attempts": attempts},
            "native_verification": {"passed": native_passed, "details": native_summary},
            "proof": file_proof,
            "error": None if outcome == "passed" else sanitize_text(raw_err, real_home, root),
        }
        if args.receipt:
            args.receipt.parent.mkdir(parents=True, exist_ok=True)
            args.receipt.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2))
        return 0 if (outcome == "passed" and receipt["selected_matches"] and budget_binding_exact and invocations == 1 and receipt["billing"]["subscription_only"] and native_passed) else 1
    finally:
        if proc is not None:
            stop(proc)
        if not args.keep_scratch:
            shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
